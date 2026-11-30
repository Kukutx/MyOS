//! A loaded user process owns its address space and saved CPU context.
//! Every system call returns through the dispatcher on the kernel root.
use crate::{address_space::{self,Space,Error},user::{Context,Exit}};
use heimdall_memory::pool::FramePool;
use heimdall_executable::abi::{self,Call};
use heimdall_hal::Clock;
use heimdall_identity::{Issuer,Domain};
use heimdall_scheduler::{Deadlines,TaskId,lifecycle::{Policy,Scheduler,RoundRobin}};
#[derive(Debug,PartialEq,Eq)]
enum Event{Syscall,Yielded,Preempted,SleepUntil(u64),Exited(u64),Fault(Exit)}
struct Process{space:Space,context:Context,terminal:bool}
impl Process{
    /// SAFETY: exclusive bootstrap CPU, initialized user boundary and pool.
    unsafe fn load<const R:usize,const A:usize>(pool:&mut FramePool<R,A>,bytes:&[u8])->Result<Self,Error>{
        let (space,context)=unsafe{address_space::load_elf(pool,bytes)?};
        Ok(Self{space,context,terminal:false})
    }
    /// SAFETY: same ownership contract as load. The caller grants a bounded
    /// output capability; no user-controlled pointer crosses this interface.
    unsafe fn step<const R:usize,const A:usize>(&mut self,pool:&FramePool<R,A>,mut output:impl FnMut(&[u8])->Result<(),()>)->Result<Event,Error>{
        if self.terminal{return Err(Error::Busy);}
        let exit=unsafe{self.space.with_active(||self.context.resume(true))?};
        match exit.kind{
            0=>{self.terminal=true;Ok(Event::Exited(exit.value))}
            3=>Ok(Event::Preempted),
            5=>{
                let regs=&mut self.context.regs;
                let call=Call::decode(regs[14],regs[9],regs[10]);
                let value=match call{
                    Err(e)=>e,
                    Ok(Call::Version)=>abi::VERSION,
                    Ok(Call::Clock)=>crate::interrupts::PitClock.now_ns(),
                    Ok(Call::SleepUntil(deadline))=>{
                        regs[14]=0;return Ok(Event::SleepUntil(deadline));
                    }
                    Ok(Call::Yield)=>{regs[14]=0;return Ok(Event::Yielded);}
                    Ok(Call::Exit(status))=>{self.terminal=true;return Ok(Event::Exited(status));}
                    Ok(Call::Write{address,len})=>{
                        let mut bytes=[0u8;abi::MAX_WRITE];
                        match self.space.copy_from_user(pool,address,&mut bytes[..len]){
                            Err(Error::UserRange)=>abi::EFAULT,
                            Err(e)=>return Err(e),
                            Ok(())=>if len==0||output(&bytes[..len]).is_ok(){len as u64}else{abi::EIO},
                        }
                    }
                };
                regs[14]=value;Ok(Event::Syscall)
            }
            _=>{self.terminal=true;Ok(Event::Fault(exit))}
        }
    }
    // Explicit cancellation/reap is permitted between steps, never while
    // running on the process root.
    fn destroy<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>)->Result<(),Error>{self.space.clear(pool)}
}
/// A process identity is local to one manager and never recycled.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
struct Handle{domain:Domain,slot:usize,id:TaskId}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
enum Completion{Exit(u64),Fault(Exit),Cancelled,Kernel(Error)}
struct Record{handle:Handle,process:Option<Process>,completion:Option<Completion>}
#[derive(Debug,PartialEq,Eq)]
enum ManagerError{InvalidHandle,Full,IdentityExhausted,NotExited,Invariant,Memory(Error)}
impl From<Error> for ManagerError{fn from(e:Error)->Self{Self::Memory(e)}}
/// Owns the exclusive pool borrow for the lifetime of every loaded process.
/// A terminal record retains status, not address-space resources.
struct Manager<'a,P:Policy,const N:usize,const R:usize,const A:usize>{
    pool:&'a mut FramePool<R,A>,scheduler:Scheduler<P,N>,
    records:[Option<Record>;N],issuer:Issuer,next:u64,deadlines:Deadlines<N>,
}
impl<'a,P:Policy,const N:usize,const R:usize,const A:usize> Manager<'a,P,N,R,A>{
    /// SAFETY: initialized user boundary, boot CPU, interrupts disabled,
    /// exclusive identity-mapped frame pool, no nested dispatcher.
    unsafe fn new(pool:&'a mut FramePool<R,A>,policy:P)->Self{
        Self{pool,scheduler:Scheduler::new(policy),records:[const{None};N],issuer:Issuer::new(),next:0,deadlines:Deadlines::new()}
    }
    fn checked(&self,handle:Handle)->Result<usize,ManagerError>{
        if self.issuer.current()!=Some(handle.domain)||
            !self.records.get(handle.slot).and_then(Option::as_ref).is_some_and(|r|r.handle==handle){
            return Err(ManagerError::InvalidHandle);
        }
        Ok(handle.slot)
    }
    fn spawn(&mut self,bytes:&[u8])->Result<Handle,ManagerError>{
        let slot=self.records.iter().position(Option::is_none).ok_or(ManagerError::Full)?;
        let next=self.next.checked_add(1).ok_or(ManagerError::IdentityExhausted)?;
        let domain=self.issuer.issue().map_err(|_|ManagerError::IdentityExhausted)?;
        let mut process=unsafe{Process::load(self.pool,bytes)?};
        let id=TaskId(next);
        if self.scheduler.spawn(id).is_err(){
            process.destroy(self.pool)?;
            return Err(ManagerError::Invariant);
        }
        let handle=Handle{domain,slot,id};
        self.next=next;
        self.records[slot]=Some(Record{handle,process:Some(process),completion:None});
        Ok(handle)
    }
    fn completion(&self,handle:Handle)->Result<Option<Completion>,ManagerError>{
        Ok(self.records[self.checked(handle)?].as_ref().ok_or(ManagerError::Invariant)?.completion)
    }
    fn release(&mut self,slot:usize)->Result<(),ManagerError>{
        let record=self.records[slot].as_mut().ok_or(ManagerError::Invariant)?;
        if let Some(process)=record.process.as_mut(){process.destroy(self.pool)?;record.process=None;}
        Ok(())
    }
    fn next_deadline(&self)->Option<u64>{self.deadlines.next()}
    fn wake_due(&mut self)->Result<(),ManagerError>{
        let now=crate::interrupts::PitClock.now_ns();
        while let Some(slot)=self.deadlines.pop_due(now){
            let record=self.records[slot].as_ref().ok_or(ManagerError::Invariant)?;
            self.scheduler.wake_slot(slot,record.handle.id).map_err(|_|ManagerError::Invariant)?;
        }
        Ok(())
    }
    /// Run one scheduling event. Every successful dispatch is paired with
    /// a yield, block or exit. None means no runnable process at this time;
    /// next_deadline distinguishes sleeping processes from complete idleness.
    fn step(&mut self,mut output:impl FnMut(Handle,&[u8])->Result<(),()>)->Result<Option<Handle>,ManagerError>{
        self.wake_due()?;
        let Some(id)=self.scheduler.dispatch().map_err(|_|ManagerError::Invariant)?else{return Ok(None);};
        // Both admission tables choose the first vacant slot and reap in
        // lockstep. Validate the association rather than scanning task IDs.
        let slot=self.scheduler.current_slot().ok_or(ManagerError::Invariant)?;
        let record=self.records[slot].as_mut().filter(|r|r.handle.id==id).ok_or(ManagerError::Invariant)?;
        let handle=record.handle;
        let result=unsafe{record.process.as_mut().ok_or(ManagerError::Invariant)?.step(self.pool,|bytes|output(handle,bytes))};
        let completion=match result{
            Ok(Event::SleepUntil(deadline))=>{
                if deadline>crate::interrupts::PitClock.now_ns(){
                    self.deadlines.try_insert(slot,deadline).map_err(|_|ManagerError::Invariant)?;
                    if self.scheduler.block_current().is_err(){
                        self.deadlines.cancel(slot);return Err(ManagerError::Invariant);
                    }
                    return Ok(Some(handle));
                }
                None
            }
            Ok(Event::Syscall|Event::Yielded|Event::Preempted)=>None,
            Ok(Event::Exited(status))=>Some(Completion::Exit(status)),
            Ok(Event::Fault(fault))=>Some(Completion::Fault(fault)),
            Err(e)=>Some(Completion::Kernel(e)),
        };
        if let Some(status)=completion{
            self.scheduler.exit_current().map_err(|_|ManagerError::Invariant)?;
            record.completion=Some(status);
            self.release(slot)?;
        }else{self.scheduler.yield_current().map_err(|_|ManagerError::Invariant)?;}
        Ok(Some(handle))
    }
    fn cancel(&mut self,handle:Handle)->Result<(),ManagerError>{
        let slot=self.checked(handle)?;
        let record=self.records[slot].as_mut().ok_or(ManagerError::Invariant)?;
        if record.completion.is_some(){return Err(ManagerError::NotExited);}
        self.scheduler.terminate(handle.id).map_err(|_|ManagerError::Invariant)?;
        self.deadlines.cancel(slot);
        record.completion=Some(Completion::Cancelled);
        self.release(slot)
    }
    fn reap(&mut self,handle:Handle)->Result<Completion,ManagerError>{
        let slot=self.checked(handle)?;
        let status=self.completion(handle)?.ok_or(ManagerError::NotExited)?;
        self.release(slot)?;
        self.scheduler.reap(handle.id).map_err(|_|ManagerError::Invariant)?;
        self.records[slot]=None;Ok(status)
    }
}
impl<P:Policy,const N:usize,const R:usize,const A:usize> Drop for Manager<'_,P,N,R,A>{
    fn drop(&mut self){
        // No process root can be active between calls. If this invariant
        // fails, halt rather than silently abandoning physical ownership.
        for record in self.records.iter_mut().flatten(){
            if let Some(process)=record.process.as_mut(){
                if process.destroy(self.pool).is_err(){crate::halt();}
            }
        }
    }
}
extern "C"{static heimdall_syscall_fixture_start:u8;static heimdall_syscall_fixture_end:u8;}
/// SAFETY: boot CPU, user gates/TSS initialized, exclusive frame pool.
pub unsafe fn probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<(),Error>{
    use core::ptr::addr_of;
    fn put(b:&mut[u8],offset:usize,value:u64,len:usize){b[offset..offset+len].copy_from_slice(&value.to_le_bytes()[..len]);}
    let start=addr_of!(heimdall_syscall_fixture_start) as usize;
    let end=addr_of!(heimdall_syscall_fixture_end) as usize;
    let size=end.checked_sub(start).filter(|n|*n>0&&*n<=4096).ok_or(Error::Probe)?;
    let code=unsafe{core::slice::from_raw_parts(start as *const u8,size)};
    let mut elf=[0u8;8192];
    elf[..7].copy_from_slice(&[0x7f,b'E',b'L',b'F',2,1,1]);
    for (o,v,n) in [(16,2,2),(18,62,2),(20,1,4),(24,0x80000000,8),(32,64,8),(52,64,2),(54,56,2),(56,2,2),
        (64,1,4),(68,5,4),(72,4096,8),(80,0x80000000,8),(96,size as u64,8),(104,size as u64,8),(112,4096,8),
        (120,1,4),(124,6,4),(128,8192,8),(136,0x80200000,8),(152,0,8),(160,8192,8),(168,4096,8)]{put(&mut elf,o,v,n);}
    elf[4096..4096+size].copy_from_slice(code);
    let before=pool.available();let live=pool.outstanding();
    let mut process=unsafe{Process::load(pool,&elf)?};
    let checked=(||->Result<(),Error>{
        let mut writes=0;let mut yields=0;let mut calls=0;
        for _ in 0..64{
            match unsafe{process.step(pool,|bytes|{
                if bytes!=b"ABCD"{return Err(());}
                writes+=1;Ok(())
            })?}{
                Event::Syscall=>calls+=1,
                Event::Yielded=>yields+=1,
                Event::Preempted=>{},
                Event::SleepUntil(_)=>return Err(Error::Probe),
                Event::Exited(status)=>{
                    if status!=42||writes!=1||yields!=1||calls!=7{return Err(Error::Probe);}
                    if unsafe{process.step(pool,|_|Err(()))}!=Err(Error::Busy){return Err(Error::Probe);}
                    return Ok(());
                }
                Event::Fault(_)=>return Err(Error::Probe),
            }
        }
        Err(Error::Probe)
    })();
    process.destroy(pool)?;
    if pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked
}

fn fixture(code:&[u8])->[u8;8192]{
    fn put(b:&mut[u8],offset:usize,value:u64,len:usize){b[offset..offset+len].copy_from_slice(&value.to_le_bytes()[..len]);}
    let mut elf=[0u8;8192];
    elf[..7].copy_from_slice(&[0x7f,b'E',b'L',b'F',2,1,1]);
    for (o,v,n) in [(16,2,2),(18,62,2),(20,1,4),(24,0x80000000,8),(32,64,8),(52,64,2),(54,56,2),(56,1,2),
        (64,1,4),(68,5,4),(72,4096,8),(80,0x80000000,8),(96,code.len() as u64,8),(104,code.len() as u64,8),(112,4096,8)]{put(&mut elf,o,v,n);}
    elf[4096..4096+code.len()].copy_from_slice(code);elf
}
/// SAFETY: same ownership contract as probe. Exercises the generic manager
/// with independent ELF roots, timer preemption, faults, cancellation and reuse.
pub unsafe fn manager_probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<(),Error>{
    let before=pool.available();let live=pool.outstanding();
    let mut foreign=unsafe{Manager::<_,1,R,A>::new(pool,RoundRobin::default())};
    let loop_image=fixture(&[0xeb,0xfe]);
    let old=foreign.spawn(&loop_image).map_err(|_|Error::Probe)?;
    drop(foreign);
    if pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    let mut manager=unsafe{Manager::<_,3,R,A>::new(pool,RoundRobin::default())};
    let checked=(||->Result<(),ManagerError>{
        if manager.completion(old)!=Err(ManagerError::InvalidHandle)||
            manager.spawn(b"bad")!=Err(ManagerError::Memory(Error::Executable)){return Err(ManagerError::Invariant);}
        let a=manager.spawn(&loop_image)?;
        // syscall yield; exit(42)
        let b=manager.spawn(&fixture(&[0xb8,1,0,0,0,0xcd,0x81,0xb8,2,0,0,0,0xbf,42,0,0,0,0xcd,0x81]))?;
        let c=manager.spawn(&fixture(&[0x0f,0x0b]))?;
        if manager.spawn(&loop_image)!=Err(ManagerError::Full)||manager.reap(a)!=Err(ManagerError::NotExited){return Err(ManagerError::Invariant);}
        let full=manager.pool.outstanding();
        let mut observed=[0usize;3];
        for _ in 0..32{
            let Some(handle)=manager.step(|_,_|Err(()))?else{break;};
            observed[handle.slot]+=1;
            if manager.completion(b)?.is_some()&&manager.completion(c)?.is_some(){break;}
        }
        if manager.completion(b)?!=Some(Completion::Exit(42))||
            !matches!(manager.completion(c)?,Some(Completion::Fault(Exit{kind:4,value:6,error:0})))||
            observed.iter().any(|n|*n==0)||manager.pool.outstanding()>=full{return Err(ManagerError::Invariant);}
        if manager.reap(b)?!=Completion::Exit(42){return Err(ManagerError::Invariant);}
        let fresh=manager.spawn(&loop_image)?;
        if fresh.slot!=b.slot||fresh==b||manager.cancel(b)!=Err(ManagerError::InvalidHandle){return Err(ManagerError::Invariant);}
        manager.cancel(a)?;manager.cancel(fresh)?;
        if manager.reap(a)?!=Completion::Cancelled||manager.reap(fresh)?!=Completion::Cancelled||
            manager.step(|_,_|Err(()))?.is_some(){return Err(ManagerError::Invariant);}
        manager.reap(c)?;
        if manager.pool.available()!=before||manager.pool.outstanding()!=live{return Err(ManagerError::Invariant);}
        // Exercise automatic teardown of a still-runnable process.
        manager.spawn(&loop_image)?;
        Ok(())
    })();
    drop(manager);
    if pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked.map_err(|_|Error::Probe)
}

/// SAFETY: same ownership contract as manager_probe.
pub unsafe fn sleep_probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<(),Error>{
    let before=pool.available();let live=pool.outstanding();
    let mut manager=unsafe{Manager::<_,2,R,A>::new(pool,RoundRobin::default())};
    let checked=(||->Result<(),ManagerError>{
        // mov rdi,-1; mov eax,5; int 81; ud2. Cancellation must remove
        // its outstanding timer before the same record slot can be reused.
        let forever=fixture(&[0x48,0xc7,0xc7,0xff,0xff,0xff,0xff,0xb8,5,0,0,0,0xcd,0x81,0x0f,0x0b]);
        let old=manager.spawn(&forever)?;
        for _ in 0..16{
            manager.step(|_,_|Err(()))?;
            if manager.next_deadline().is_some(){break;}
        }
        if manager.next_deadline()!=Some(u64::MAX)||manager.step(|_,_|Err(()))?.is_some(){return Err(ManagerError::Invariant);}
        manager.cancel(old)?;
        if manager.next_deadline().is_some()||manager.reap(old)?!=Completion::Cancelled{return Err(ManagerError::Invariant);}
        // Clock; add 100,000,000 ns; sleep until; exit with return code.
        let image=fixture(&[0xb8,3,0,0,0,0xcd,0x81,0x48,0x05,0x00,0xe1,0xf5,0x05,
            0x48,0x89,0xc7,0xb8,5,0,0,0,0xcd,0x81,0x48,0x89,0xc7,0xb8,2,0,0,0,0xcd,0x81]);
        let new=manager.spawn(&image)?;
        if new.slot!=old.slot||new==old{return Err(ManagerError::Invariant);}
        let clock=crate::interrupts::PitClock;
        let mut deadline=None;
        for _ in 0..64{
            let dispatched=manager.step(|_,_|Err(()))?;
            if let Some(at)=manager.next_deadline(){deadline=Some(at);}
            if manager.completion(new)?.is_some(){break;}
            if dispatched.is_none(){
                if manager.next_deadline().is_none(){return Err(ManagerError::Invariant);}
                unsafe{clock.wait_tick();}
            }
        }
        if deadline.is_none_or(|at|clock.now_ns()<at)||manager.next_deadline().is_some()||
            manager.reap(new)?!=Completion::Exit(0){return Err(ManagerError::Invariant);}
        Ok(())
    })();
    drop(manager);
    if pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked.map_err(|_|Error::Probe)
}
