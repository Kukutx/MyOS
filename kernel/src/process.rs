//! A loaded user process owns its address space and saved CPU context.
//! Every system call returns through the dispatcher on the kernel root.
use crate::{address_space::{self,Space,Error},user::{Context,Exit}};
use heimdall_memory::pool::FramePool;
use heimdall_executable::abi::{self,Call};
use heimdall_hal::Clock;
use heimdall_vfs::{FileSystem,Path,Kind};
use heimdall_identity::{Issuer,Domain};
use heimdall_scheduler::{Deadlines,TaskId,lifecycle::{Policy,Scheduler,RoundRobin},ipc::{self,Endpoint,Mailboxes}};
#[derive(Debug,PartialEq,Eq)]
enum Event{Syscall,Yielded,Preempted,SleepUntil(u64),Send{grant:usize,payload:u64},ReceiveUntil(u64),Read{descriptor:usize,address:u64,len:usize},Close(usize),Seek{descriptor:usize,offset:u64},Exited(u64),Fault(Exit)}
struct Process{space:Space,context:Context,terminal:bool}
impl Process{
    /// SAFETY: exclusive bootstrap CPU, initialized user boundary and pool.
    unsafe fn load<const R:usize,const A:usize>(pool:&mut FramePool<R,A>,bytes:&[u8])->Result<Self,Error>{
        unsafe{Self::load_limited(pool,bytes,usize::MAX)}
    }
    unsafe fn load_limited<const R:usize,const A:usize>(pool:&mut FramePool<R,A>,bytes:&[u8],frames:usize)->Result<Self,Error>{
        let (space,context)=unsafe{address_space::load_elf_limited(pool,bytes,frames)?};
        Ok(Self{space,context,terminal:false})
    }
    /// SAFETY: same ownership contract as load. The caller grants a bounded
    /// output capability; no user-controlled pointer crosses this interface.
    unsafe fn step<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>,mut output:impl FnMut(&[u8])->Result<(),()>)->Result<Event,Error>{
        if self.terminal{return Err(Error::Busy);}
        let exit=unsafe{self.space.with_active(pool,||self.context.resume(true))?};
        match exit.kind{
            // Managed processes exit only through ABI call 2. The raw
            // vector 0x80 gate serves the fixed user-boundary probes; here it
            // is an unsupported entry and terminates the process as a fault.
            3=>Ok(Event::Preempted),
            5=>{
                let regs=&mut self.context.regs;
                let call=Call::decode_args(regs[14],regs[9],regs[10],regs[11]);
                let value=match call{
                    Err(e)=>e,
                    Ok(Call::Version)=>abi::VERSION,
                    Ok(Call::Clock)=>crate::interrupts::PitClock.now_ns(),
                    Ok(Call::SleepUntil(deadline))=>{
                        regs[14]=0;return Ok(Event::SleepUntil(deadline));
                    }
                    Ok(Call::Send{grant,payload})=>return Ok(Event::Send{grant,payload}),
                    Ok(Call::ReceiveUntil(deadline))=>return Ok(Event::ReceiveUntil(deadline)),
                    Ok(Call::Yield)=>{regs[14]=0;return Ok(Event::Yielded);}
                    Ok(Call::Exit(status))=>{self.terminal=true;return Ok(Event::Exited(status));}
                    Ok(Call::Map{address,pages})=>match self.space.map_anonymous(pool,address,pages){
                        Ok(())=>0,Err(Error::Occupied)=>abi::EEXIST,
                        Err(Error::Capacity|Error::Memory)=>abi::ENOMEM,Err(Error::UserRange)=>abi::EINVAL,
                        Err(e)=>return Err(e),
                    },
                    Ok(Call::Unmap{address,pages})=>match self.space.unmap_anonymous(pool,address,pages){
                        Ok(())=>0,Err(Error::UserRange)=>abi::EINVAL,Err(e)=>return Err(e),
                    },
                    Ok(Call::Protect{address,pages,writable})=>match self.space.protect_anonymous(pool,address,pages,writable){
                        Ok(())=>0,Err(Error::UserRange)=>abi::EINVAL,Err(e)=>return Err(e),
                    },
                    Ok(Call::Read{descriptor,address,len})=>return Ok(Event::Read{descriptor,address,len}),
                    Ok(Call::Close(fd))=>return Ok(Event::Close(fd)),
                    Ok(Call::Seek{descriptor,offset})=>return Ok(Event::Seek{descriptor,offset}),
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
enum Completion{Exit(u64),Fault(Exit),Cancelled,BudgetExhausted,Kernel(Error),DispatchError(ManagerError)}
#[derive(Clone,Copy)]
struct ReadDescriptor<'a>{fs:&'a dyn FileSystem,path:Path<'a>,offset:u64}
struct Record<'a>{
    handle:Handle,process:Option<Process>,completion:Option<Completion>,
    mailbox:Option<Endpoint>,grants:[Option<Handle>;abi::MAX_SEND_GRANTS],receiving:bool,
    files:[Option<ReadDescriptor<'a>>;abi::MAX_DESCRIPTORS],
    remaining_entries:Option<u64>,
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
enum ManagerError{InvalidHandle,Full,IdentityExhausted,NotExited,Invariant,Memory(Error),Mail(ipc::Error)}
impl From<Error> for ManagerError{fn from(e:Error)->Self{Self::Memory(e)}}
/// Owns the exclusive pool borrow for the lifetime of every loaded process.
/// A terminal record retains status, not address-space resources.
struct Manager<'a,P:Policy,const N:usize,const R:usize,const A:usize>{
    pool:&'a mut FramePool<R,A>,scheduler:Scheduler<P,N>,
    records:[Option<Record<'a>>;N],issuer:Issuer,next:u64,deadlines:Deadlines<N>,mail:Mailboxes<u64,N,8>,
}
impl<'a,P:Policy,const N:usize,const R:usize,const A:usize> Manager<'a,P,N,R,A>{
    /// SAFETY: initialized user boundary, boot CPU, interrupts disabled,
    /// exclusive identity-mapped frame pool, no nested dispatcher.
    unsafe fn new(pool:&'a mut FramePool<R,A>,policy:P)->Self{
        Self{pool,scheduler:Scheduler::new(policy),records:[const{None};N],issuer:Issuer::new(),next:0,deadlines:Deadlines::new(),mail:Mailboxes::new()}
    }
    fn checked(&self,handle:Handle)->Result<usize,ManagerError>{
        if self.issuer.current()!=Some(handle.domain)||
            !self.records.get(handle.slot).and_then(Option::as_ref).is_some_and(|r|r.handle==handle){
            return Err(ManagerError::InvalidHandle);
        }
        Ok(handle.slot)
    }
    fn spawn(&mut self,bytes:&[u8])->Result<Handle,ManagerError>{
        self.spawn_limited(bytes,usize::MAX)
    }
    /// The caller sets a per-process ceiling on owned physical frames,
    /// including the loaded image, stacks, roots and sparse page tables.
    fn spawn_limited(&mut self,bytes:&[u8],frames:usize)->Result<Handle,ManagerError>{
        self.spawn_budgeted(bytes,frames,None)
    }
    /// Optional lifetime bound on actual user-mode entries. Syscalls and
    /// timer-driven returns both consume one entry. A zero budget is a
    /// valid admitted process that must never execute user code.
    fn spawn_budgeted(&mut self,bytes:&[u8],frames:usize,entries:Option<u64>)->Result<Handle,ManagerError>{
        let slot=self.records.iter().position(Option::is_none).ok_or(ManagerError::Full)?;
        let next=self.next.checked_add(1).ok_or(ManagerError::IdentityExhausted)?;
        let domain=self.issuer.issue().map_err(|_|ManagerError::IdentityExhausted)?;
        let mut process=unsafe{Process::load_limited(self.pool,bytes,frames)?};
        let id=TaskId(next);
        let mailbox=match self.mail.open(id){
            Ok(m)=>m,Err(e)=>{process.destroy(self.pool)?;return Err(ManagerError::Mail(e));}
        };
        if self.scheduler.spawn(id).is_err(){
            self.mail.close(mailbox).map_err(ManagerError::Mail)?;
            process.destroy(self.pool)?;
            return Err(ManagerError::Invariant);
        }
        let handle=Handle{domain,slot,id};
        self.next=next;
        self.records[slot]=Some(Record{handle,process:Some(process),completion:None,mailbox:Some(mailbox),grants:[None;abi::MAX_SEND_GRANTS],receiving:false,files:[None;abi::MAX_DESCRIPTORS],remaining_entries:entries});
        Ok(handle)
    }
    fn completion(&self,handle:Handle)->Result<Option<Completion>,ManagerError>{
        Ok(self.records[self.checked(handle)?].as_ref().ok_or(ManagerError::Invariant)?.completion)
    }
    fn release(&mut self,slot:usize)->Result<(),ManagerError>{
        let record=self.records[slot].as_mut().ok_or(ManagerError::Invariant)?;
        if let Some(process)=record.process.as_mut(){process.destroy(self.pool)?;record.process=None;}
        if let Some(mailbox)=record.mailbox{
            self.mail.discard(mailbox).map_err(ManagerError::Mail)?;record.mailbox=None;
        }
        record.grants.fill(None);record.receiving=false;record.files.fill(None);
        Ok(())
    }
    /// Kernel-only grant installation. A user supplies the small local index,
    /// never a raw scheduler ID or an unchecked endpoint. A reused target
    /// slot cannot inherit an old grant.
    fn grant_send(&mut self,source:Handle,index:usize,target:Handle)->Result<(),ManagerError>{
        let src=self.checked(source)?;let dst=self.checked(target)?;
        if self.records[dst].as_ref().is_none_or(|r|r.completion.is_some()){return Err(ManagerError::InvalidHandle);}
        let record=self.records[src].as_mut().filter(|r|r.completion.is_none()).ok_or(ManagerError::InvalidHandle)?;
        *record.grants.get_mut(index).ok_or(ManagerError::InvalidHandle)?=Some(target);
        Ok(())
    }
    /// Grant a read-only file in an explicit backend namespace. The user
    /// cannot open arbitrary paths or acquire permissions by guessing IDs.
    fn grant_read(&mut self,handle:Handle,fd:usize,fs:&'a dyn FileSystem,path:Path<'a>)->Result<(),ManagerError>{
        let slot=self.checked(handle)?;
        let record=self.records[slot].as_mut().filter(|r|r.completion.is_none()).ok_or(ManagerError::InvalidHandle)?;
        let target=record.files.get_mut(fd).ok_or(ManagerError::InvalidHandle)?;
        if target.is_some(){return Err(ManagerError::InvalidHandle);}
        // Reject stale processes and unavailable descriptor slots before
        // invoking even a read-only callback on an arbitrary backend.
        if !fs.metadata(path).is_ok_and(|m|m.kind==Kind::File){return Err(ManagerError::InvalidHandle);}
        *target=Some(ReadDescriptor{fs,path,offset:0});Ok(())
    }
    fn read_file(&mut self,slot:usize,fd:usize,address:u64,len:usize)->Result<u64,ManagerError>{
        let record=self.records[slot].as_mut().ok_or(ManagerError::Invariant)?;
        let Some(file)=record.files.get_mut(fd).and_then(Option::as_mut)else{return Ok(abi::EBADF);};
        if len>abi::MAX_READ{return Ok(abi::EINVAL);}
        let space=&mut record.process.as_mut().ok_or(ManagerError::Invariant)?.space;
        // Preflight even before touching the backend; a failed transfer
        // does not change the descriptor cursor or any user bytes.
        match space.validate_user_range(self.pool,address,len,true){
            Ok(())=>{},Err(Error::UserRange)=>return Ok(abi::EFAULT),Err(e)=>return Err(e.into()),
        }
        if len==0{return Ok(0);}
        let mut bytes=[0u8;abi::MAX_READ];
        let n=match file.fs.read_at(file.path,file.offset,&mut bytes[..len]){
            Ok(n) if n<=len=>n,_=>return Ok(abi::EIO),
        };
        let Some(next)=file.offset.checked_add(n as u64)else{return Ok(abi::EIO);};
        space.copy_to_user(self.pool,address,&bytes[..n])?;
        file.offset=next;Ok(n as u64)
    }
    fn close_file(&mut self,slot:usize,fd:usize)->Result<u64,ManagerError>{
        let record=self.records[slot].as_mut().ok_or(ManagerError::Invariant)?;
        Ok(if record.files.get_mut(fd).and_then(Option::take).is_some(){0}else{abi::EBADF})
    }
    fn seek_file(&mut self,slot:usize,fd:usize,offset:u64)->Result<u64,ManagerError>{
        let record=self.records[slot].as_mut().ok_or(ManagerError::Invariant)?;
        let Some(file)=record.files.get_mut(fd).and_then(Option::as_mut)else{return Ok(abi::EBADF);};
        file.offset=offset;Ok(0)
    }
    fn receive_result(&mut self,slot:usize,status:u64,message:Option<ipc::Message<u64>>)->Result<(),ManagerError>{
        let record=self.records[slot].as_mut().ok_or(ManagerError::Invariant)?;
        let regs=&mut record.process.as_mut().ok_or(ManagerError::Invariant)?.context.regs;
        regs[14]=status;
        // RDI payload, RSI sender identity; both zero on failure.
        regs[9]=message.as_ref().map_or(0,|m|m.payload);
        regs[10]=message.map_or(0,|m|m.sender.0);
        record.receiving=false;
        Ok(())
    }
    fn send(&mut self,slot:usize,grant:usize,payload:u64)->Result<u64,ManagerError>{
        self.send_at(slot,grant,payload,crate::interrupts::PitClock.now_ns())
    }
    fn send_at(&mut self,slot:usize,grant:usize,payload:u64,now:u64)->Result<u64,ManagerError>{
        // A sender may have run across a receiver's deadline after the
        // pre-dispatch wake pass. Expire waits before delivering new messages.
        self.wake_due_at(now)?;
        let source=self.records[slot].as_ref().ok_or(ManagerError::Invariant)?;
        let Some(target)=source.grants.get(grant).copied().flatten()else{return Ok(abi::EACCES);};
        let Ok(dst)=self.checked(target)else{return Ok(abi::EACCES);};
        let record=self.records[dst].as_ref().ok_or(ManagerError::Invariant)?;
        let Some(to)=record.mailbox else{return Ok(abi::EACCES);};
        let waiting=record.receiving;
        let from=source.mailbox.ok_or(ManagerError::Invariant)?;
        match self.mail.send(from,to,payload){
            Err(e) if e.reason==ipc::Error::Full=>return Ok(abi::EAGAIN),
            Err(e)=>return Err(ManagerError::Mail(e.reason)),
            Ok(())=>{}
        }
        if waiting{
            let message=self.mail.receive(to).map_err(ManagerError::Mail)?;
            self.receive_result(dst,0,Some(message))?;
            self.deadlines.cancel(dst);
            self.scheduler.wake_slot(dst,target.id).map_err(|_|ManagerError::Invariant)?;
        }
        Ok(0)
    }
    fn next_deadline(&self)->Option<u64>{self.deadlines.next()}
    fn wake_due(&mut self)->Result<(),ManagerError>{
        self.wake_due_at(crate::interrupts::PitClock.now_ns())
    }
    fn wake_due_at(&mut self,now:u64)->Result<(),ManagerError>{
        while let Some(slot)=self.deadlines.pop_due(now){
            let record=self.records[slot].as_ref().ok_or(ManagerError::Invariant)?;
            let id=record.handle.id;
            if record.receiving{self.receive_result(slot,abi::ETIMEDOUT,None)?;}
            self.scheduler.wake_slot(slot,id).map_err(|_|ManagerError::Invariant)?;
        }
        Ok(())
    }
    /// Run one scheduling event. Every successful dispatch is paired with
    /// a yield, block or exit. None means no runnable process at this time;
    /// next_deadline distinguishes sleeping processes from complete idleness.
    fn step(&mut self,mut output:impl FnMut(Handle,&[u8])->Result<(),()>)->Result<Option<Handle>,ManagerError>{
        self.wake_due()?;
        let Some(id)=self.scheduler.dispatch().map_err(|_|ManagerError::Invariant)?else{return Ok(None);};
        // A dispatcher-side error after user execution must not leave the
        // task Running or permit it to resume with a missing syscall result.
        let result=self.step_dispatched(id,&mut output);
        if let Err(error)=result{
            if let Some(slot)=self.scheduler.current_slot(){
                self.scheduler.exit_current().map_err(|_|ManagerError::Invariant)?;
                self.deadlines.cancel(slot);
                let record=self.records.get_mut(slot).and_then(Option::as_mut)
                    .filter(|r|r.handle.id==id).ok_or(ManagerError::Invariant)?;
                record.completion=Some(Completion::DispatchError(error));
                self.release(slot)?;
            }
        }
        result
    }
    fn step_dispatched(&mut self,id:TaskId,mut output:impl FnMut(Handle,&[u8])->Result<(),()>)->Result<Option<Handle>,ManagerError>{
        // Both admission tables choose the first vacant slot and reap in
        // lockstep. Validate the association rather than scanning task IDs.
        let slot=self.scheduler.current_slot().ok_or(ManagerError::Invariant)?;
        let record=self.records[slot].as_mut().filter(|r|r.handle.id==id).ok_or(ManagerError::Invariant)?;
        let handle=record.handle;
        if let Some(remaining)=&mut record.remaining_entries{
            if *remaining==0{
                self.scheduler.exit_current().map_err(|_|ManagerError::Invariant)?;
                record.completion=Some(Completion::BudgetExhausted);
                self.release(slot)?;
                return Ok(Some(handle));
            }
            *remaining-=1;
        }
        let result=unsafe{record.process.as_mut().ok_or(ManagerError::Invariant)?.step(self.pool,|bytes|output(handle,bytes))};
        let completion=match result{
            Ok(Event::Read{descriptor,address,len})=>{
                let status=self.read_file(slot,descriptor,address,len)?;
                self.records[slot].as_mut().ok_or(ManagerError::Invariant)?.process.as_mut()
                    .ok_or(ManagerError::Invariant)?.context.regs[14]=status;
                None
            }
            Ok(Event::Close(fd))=>{
                let status=self.close_file(slot,fd)?;
                self.records[slot].as_mut().ok_or(ManagerError::Invariant)?.process.as_mut()
                    .ok_or(ManagerError::Invariant)?.context.regs[14]=status;
                None
            }
            Ok(Event::Seek{descriptor,offset})=>{
                let status=self.seek_file(slot,descriptor,offset)?;
                self.records[slot].as_mut().ok_or(ManagerError::Invariant)?.process.as_mut()
                    .ok_or(ManagerError::Invariant)?.context.regs[14]=status;
                None
            }
            Ok(Event::Send{grant,payload})=>{
                let status=self.send(slot,grant,payload)?;
                self.records[slot].as_mut().ok_or(ManagerError::Invariant)?.process.as_mut()
                    .ok_or(ManagerError::Invariant)?.context.regs[14]=status;
                None
            }
            Ok(Event::ReceiveUntil(deadline))=>{
                let endpoint=record.mailbox.ok_or(ManagerError::Invariant)?;
                match self.mail.receive(endpoint){
                    Ok(message)=>self.receive_result(slot,0,Some(message))?,
                    Err(ipc::Error::Empty)=>{
                        if deadline==0{self.receive_result(slot,abi::EAGAIN,None)?;}
                        else if deadline<=crate::interrupts::PitClock.now_ns(){self.receive_result(slot,abi::ETIMEDOUT,None)?;}
                        else{
                            self.deadlines.try_insert(slot,deadline).map_err(|_|ManagerError::Invariant)?;
                            if self.scheduler.block_current().is_err(){self.deadlines.cancel(slot);return Err(ManagerError::Invariant);}
                            record.receiving=true;return Ok(Some(handle));
                        }
                    }
                    Err(e)=>return Err(ManagerError::Mail(e)),
                }
                None
            }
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
            self.records[slot].as_mut().ok_or(ManagerError::Invariant)?.completion=Some(status);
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
                Event::SleepUntil(_)|Event::Send{..}|Event::ReceiveUntil(_)|Event::Read{..}|Event::Close(_)|Event::Seek{..}=>return Err(Error::Probe),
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
    let mut elf=[0u8;8192];fixture_into(&mut elf,code);elf
}
#[inline(never)]
fn fixture_into(elf:&mut[u8],code:&[u8]){
    fn put(b:&mut[u8],offset:usize,value:u64,len:usize){b[offset..offset+len].copy_from_slice(&value.to_le_bytes()[..len]);}
    elf.fill(0);
    elf[..7].copy_from_slice(&[0x7f,b'E',b'L',b'F',2,1,1]);
    for (o,v,n) in [(16,2,2),(18,62,2),(20,1,4),(24,0x80000000,8),(32,64,8),(52,64,2),(54,56,2),(56,1,2),
        (64,1,4),(68,5,4),(72,4096,8),(80,0x80000000,8),(96,code.len() as u64,8),(104,code.len() as u64,8),(112,4096,8)]{put(elf,o,v,n);}
    elf[4096..4096+code.len()].copy_from_slice(code);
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
        // The raw vector 0x80 probe gate is not an ABI exit for managed
        // processes: mov eax,42; int 0x80 must complete as a fault.
        let raw=manager.spawn(&fixture(&[0xb8,42,0,0,0,0xcd,0x80]))?;
        for _ in 0..4{if manager.completion(raw)?.is_some()||manager.step(|_,_|Err(()))?.is_none(){break;}}
        if !matches!(manager.reap(raw)?,Completion::Fault(Exit{kind:0,value:42,..})){return Err(ManagerError::Invariant);}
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
        // Inject a duplicate deadline on a runnable task. Its sleep
        // syscall must fail without stranding the scheduler in Running.
        let broken=manager.spawn(&forever)?;
        manager.deadlines.try_insert(broken.slot,u64::MAX).map_err(|_|ManagerError::Invariant)?;
        let mut failed=false;
        for _ in 0..16{
            match manager.step(|_,_|Err(())){
                Err(ManagerError::Invariant)=>{failed=true;break;}
                Ok(Some(h)) if h==broken=>{},
                _=>return Err(ManagerError::Invariant),
            }
        }
        if !failed||manager.scheduler.current().is_some()||manager.next_deadline().is_some()||
            manager.completion(broken)?!=Some(Completion::DispatchError(ManagerError::Invariant))||
            manager.reap(broken)?!=Completion::DispatchError(ManagerError::Invariant)||
            manager.pool.available()!=before||manager.pool.outstanding()!=live{
            return Err(ManagerError::Invariant);
        }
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


/// SAFETY: same ownership contract as manager_probe.
#[inline(never)]
pub unsafe fn ipc_probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>,serial:&mut impl heimdall_hal::Console)->Result<(),Error>{
    let before=pool.available();let live=pool.outstanding();
    let mut manager=unsafe{Manager::<_,2,R,A>::new(pool,RoundRobin::default())};
    let checked=(||->Result<(),ManagerError>{
        let mut image=[0u8;8192];
        let _=serial.write(b"IPC_LOAD\r\n");
        // Receive with an indefinite deadline; exit with the received word.
        fixture_into(&mut image,&[0x48,0xc7,0xc7,0xff,0xff,0xff,0xff,0xb8,7,0,0,0,0xcd,0x81,
            0x48,0x85,0xc0,0x75,0x07,0xb8,2,0,0,0,0xcd,0x81,0x0f,0x0b]);
        let target=manager.spawn(&image)?;
        // Send 42 through local grant zero, then exit with syscall status.
        fixture_into(&mut image,&[0x31,0xff,0xbe,42,0,0,0,0xb8,6,0,0,0,0xcd,0x81,
            0x48,0x89,0xc7,0xb8,2,0,0,0,0xcd,0x81]);
        let source=manager.spawn(&image)?;
        if manager.send(source.slot,0,99)?!=abi::EACCES{return Err(ManagerError::Invariant);}
        manager.grant_send(source,0,target)?;
        let _=serial.write(b"IPC_EXCHANGE\r\n");
        for _ in 0..32{
            manager.step(|_,_|Err(()))?;
            if manager.completion(source)?.is_some()&&manager.completion(target)?.is_some(){break;}
        }
        if manager.reap(target)?!=Completion::Exit(42)||manager.reap(source)?!=Completion::Exit(0)||
            manager.next_deadline().is_some(){return Err(ManagerError::Invariant);}
        // Fill a queue, reject overflow, then reuse the receiver slot.
        let _=serial.write(b"IPC_BACKPRESSURE\r\n");
        fixture_into(&mut image,&[0xeb,0xfe]);
        let target=manager.spawn(&image)?;let source=manager.spawn(&image)?;
        manager.grant_send(source,0,target)?;
        for n in 0..8{if manager.send(source.slot,0,n)?!=0{return Err(ManagerError::Invariant);}}
        if manager.send(source.slot,0,8)?!=abi::EAGAIN{return Err(ManagerError::Invariant);}
        manager.cancel(target)?;manager.reap(target)?;
        let fresh=manager.spawn(&image)?;
        if fresh.slot!=target.slot||manager.send(source.slot,0,9)?!=abi::EACCES{return Err(ManagerError::Invariant);}
        manager.cancel(source)?;manager.reap(source)?;manager.cancel(fresh)?;manager.reap(fresh)?;
        // Deterministic boundary test: a receiver has blocked, a sender
        // is running, and the deadline expires before the send is handled.
        let _=serial.write(b"IPC_DEADLINE_ORDER\r\n");
        let target=manager.spawn(&image)?;let source=manager.spawn(&image)?;
        manager.grant_send(source,0,target)?;
        // Use the real lifecycle and mailbox, with a synthetic clock
        // sample only for the race boundary. Round-robin's cursor may
        // select either record first after previous reaps.
        if manager.scheduler.dispatch().map_err(|_|ManagerError::Invariant)?==Some(source.id){
            manager.scheduler.yield_current().map_err(|_|ManagerError::Invariant)?;
            if manager.scheduler.dispatch().map_err(|_|ManagerError::Invariant)?!=Some(target.id){return Err(ManagerError::Invariant);}
        }
        if manager.scheduler.current()!=Some(target.id){return Err(ManagerError::Invariant);}
        let at=crate::interrupts::PitClock.now_ns().checked_add(1).ok_or(ManagerError::Invariant)?;
        manager.deadlines.try_insert(target.slot,at).map_err(|_|ManagerError::Invariant)?;
        manager.records[target.slot].as_mut().ok_or(ManagerError::Invariant)?.receiving=true;
        manager.scheduler.block_current().map_err(|_|ManagerError::Invariant)?;
        if manager.scheduler.dispatch().map_err(|_|ManagerError::Invariant)?!=Some(source.id){return Err(ManagerError::Invariant);}
        if manager.send_at(source.slot,0,123,at)?!=0||manager.next_deadline().is_some(){return Err(ManagerError::Invariant);}
        let record=manager.records[target.slot].as_ref().ok_or(ManagerError::Invariant)?;
        let regs=&record.process.as_ref().ok_or(ManagerError::Invariant)?.context.regs;
        if record.receiving||regs[14]!=abi::ETIMEDOUT||regs[9]!=0||regs[10]!=0{return Err(ManagerError::Invariant);}
        let message=manager.mail.receive(record.mailbox.ok_or(ManagerError::Invariant)?).map_err(ManagerError::Mail)?;
        if message.payload!=123||message.sender!=source.id{return Err(ManagerError::Invariant);}
        manager.scheduler.yield_current().map_err(|_|ManagerError::Invariant)?;
        manager.cancel(source)?;manager.reap(source)?;manager.cancel(target)?;manager.reap(target)?;
        // Clock; add 100ms; receive until; exit with timeout result.
        let _=serial.write(b"IPC_TIMEOUT\r\n");
        fixture_into(&mut image,&[0xb8,3,0,0,0,0xcd,0x81,0x48,0x05,0,0xe1,0xf5,0x05,
            0x48,0x89,0xc7,0xb8,7,0,0,0,0xcd,0x81,0x48,0x89,0xc7,0xb8,2,0,0,0,0xcd,0x81]);
        let task=manager.spawn(&image)?;
        let mut blocked=false;
        for _ in 0..64{
            let running=manager.step(|_,_|Err(()))?;
            if manager.next_deadline().is_some(){blocked=true;}
            if manager.completion(task)?.is_some(){break;}
            if running.is_none(){unsafe{crate::interrupts::PitClock.wait_tick();}}
        }
        if !blocked||manager.reap(task)?!=Completion::Exit(abi::ETIMEDOUT)||manager.next_deadline().is_some(){
            return Err(ManagerError::Invariant);
        }
        Ok(())
    })();
    drop(manager);
    if pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked.map_err(|_|Error::Probe)
}

/// SAFETY: same ownership contract as manager_probe.
#[inline(never)]
pub unsafe fn anonymous_probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<(),Error>{
    // Construct a small ELF that maps two pages spanning a directory
    // boundary, writes both, checks overlap and unmap rejection, then
    // remaps and verifies zero-filled data before exiting.
    let mut code=[0u8;512];let mut len=0;
    fn emit(code:&mut[u8],len:&mut usize,bytes:&[u8]){code[*len..*len+bytes.len()].copy_from_slice(bytes);*len+=bytes.len();}
    fn call(code:&mut[u8],len:&mut usize,number:u8,address:u32,pages:u8,expected:i8){
        emit(code,len,&[0xb8,number,0,0,0,0xbf]);
        emit(code,len,&address.to_le_bytes());
        emit(code,len,&[0xbe,pages,0,0,0,0xcd,0x81,0x48,0x83,0xf8,expected as u8,0x74,0x02,0x0f,0x0b]);
    }
    const ADDRESS:u32=0x901ff000;
    call(&mut code,&mut len,8,ADDRESS,2,0);
    // mov ebx,address; mov qword [rbx],42; mov qword [rbx+4096],43
    emit(&mut code,&mut len,&[0xbb]);emit(&mut code,&mut len,&ADDRESS.to_le_bytes());
    emit(&mut code,&mut len,&[0x48,0xc7,0x03,42,0,0,0,0x48,0xc7,0x83,0,0x10,0,0,43,0,0,0]);
    call(&mut code,&mut len,8,ADDRESS,2,-17);
    call(&mut code,&mut len,9,ADDRESS,3,-22);
    // Check failed unmap preserved both words.
    emit(&mut code,&mut len,&[0x48,0x83,0x3b,42,0x74,0x02,0x0f,0x0b,
        0x48,0x83,0xbb,0,0x10,0,0,43,0x74,0x02,0x0f,0x0b]);
    call(&mut code,&mut len,10,ADDRESS,2,0);
    call(&mut code,&mut len,11,ADDRESS,3,-22);
    call(&mut code,&mut len,11,ADDRESS,2,0);
    call(&mut code,&mut len,10,0x80000000,1,-22);
    call(&mut code,&mut len,10,ADDRESS,2,0);
    call(&mut code,&mut len,9,0x80000000,1,-22);
    call(&mut code,&mut len,9,ADDRESS,2,0);
    call(&mut code,&mut len,8,ADDRESS,2,0);
    emit(&mut code,&mut len,&[0x48,0x83,0x3b,0,0x74,0x02,0x0f,0x0b,
        0x48,0x83,0xbb,0,0x10,0,0,0,0x74,0x02,0x0f,0x0b,
        0xb8,2,0,0,0,0x31,0xff,0xcd,0x81]);
    let before=pool.available();let live=pool.outstanding();
    let mut manager=unsafe{Manager::<_,1,R,A>::new(pool,RoundRobin::default())};
    let checked=(||->Result<(),ManagerError>{
        let task=manager.spawn(&fixture(&code[..len]))?;
        for _ in 0..64{
            manager.step(|_,_|Err(()))?;
            if manager.completion(task)?.is_some(){break;}
        }
        if manager.reap(task)?!=Completion::Exit(0){return Err(ManagerError::Invariant);}
        Ok(())
    })();
    drop(manager);
    if pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked.map_err(|_|Error::Probe)
}

/// SAFETY: same ownership contract as manager_probe.
#[inline(never)]
pub unsafe fn file_probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<(),Error>{
    use heimdall_vfs::{Entry,RamFs,Metadata,Error as FsError};
    use core::cell::Cell;
    struct Counted<'a>{fs:&'a dyn FileSystem,metadata:Cell<usize>,reads:Cell<usize>}
    impl FileSystem for Counted<'_>{
        fn metadata(&self,path:Path<'_>)->Result<Metadata,FsError>{
            self.metadata.set(self.metadata.get()+1);
            self.fs.metadata(path)
        }
        fn read_at(&self,path:Path<'_>,offset:u64,out:&mut[u8])->Result<usize,FsError>{
            self.reads.set(self.reads.get()+1);
            self.fs.read_at(path,offset,out)
        }
    }
    let path=Path::new("/proof").map_err(|_|Error::Probe)?;
    let entries=[Entry{path,data:b"ABCDEFGH"}];
    let ram=RamFs::new(&entries).map_err(|_|Error::Probe)?;
    let fs=Counted{fs:&ram,metadata:Cell::new(0),reads:Cell::new(0)};
    let before=pool.available();let live=pool.outstanding();
    let mut manager=unsafe{Manager::<_,1,R,A>::new(pool,RoundRobin::default())};
    // lea rsi,[rsp-16]; xor edi,edi; mov edx,4; mov eax,12; int 81;
    // cmp rax,4; jne fault; mov edi,[rsi]; mov eax,2; int 81; ud2.
    let mut image=[0u8;8192];
    fixture_into(&mut image,&[0x48,0x8d,0x74,0x24,0xf0,0x31,0xff,0xba,4,0,0,0,0xb8,12,0,0,0,0xcd,0x81,
        0x48,0x83,0xf8,4,0x75,9,0x8b,0x3e,0xb8,2,0,0,0,0xcd,0x81,0x0f,0x0b]);
    let checked=(||->Result<(),ManagerError>{
        let task=manager.spawn(&image)?;
        let slot=task.slot;
        let dest=0xc0000000-16;
        if manager.read_file(slot,0,dest,4)?!=abi::EBADF||
            manager.grant_read(task,abi::MAX_DESCRIPTORS,&fs,path)!=Err(ManagerError::InvalidHandle)||
            fs.metadata.get()!=0||fs.reads.get()!=0{return Err(ManagerError::Invariant);}
        manager.grant_read(task,0,&fs,path)?;
        if manager.grant_read(task,0,&fs,path)!=Err(ManagerError::InvalidHandle)||
            fs.metadata.get()!=1||
            manager.read_file(slot,0,0x80000000,4)?!=abi::EFAULT||
            fs.reads.get()!=0||
            manager.read_file(slot,0,dest,0)?!=0||fs.reads.get()!=0||
            manager.read_file(slot,0,dest,4)?!=4||fs.reads.get()!=1{return Err(ManagerError::Invariant);}
        let record=manager.records[slot].as_ref().ok_or(ManagerError::Invariant)?;
        let mut data=[0;4];record.process.as_ref().ok_or(ManagerError::Invariant)?.space.copy_from_user(manager.pool,dest,&mut data)?;
        if &data!=b"ABCD"||manager.read_file(slot,0,dest,4)?!=4||manager.read_file(slot,0,dest,4)?!=0||
            manager.seek_file(slot,0,0)?!=0||manager.close_file(slot,0)?!=0||manager.close_file(slot,0)?!=abi::EBADF{
            return Err(ManagerError::Invariant);
        }
        manager.grant_read(task,0,&fs,path)?;
        for _ in 0..16{
            manager.step(|_,_|Err(()))?;
            if manager.completion(task)?.is_some(){break;}
        }
        if manager.grant_read(task,0,&fs,path)!=Err(ManagerError::InvalidHandle)||
            fs.metadata.get()!=2||manager.reap(task)?!=Completion::Exit(0x44434241){return Err(ManagerError::Invariant);}
        let fresh=manager.spawn(&image)?;
        if fresh.slot!=slot||manager.read_file(slot,0,dest,4)?!=abi::EBADF||
            manager.grant_read(task,0,&fs,path)!=Err(ManagerError::InvalidHandle)||
            fs.metadata.get()!=2{return Err(ManagerError::Invariant);}
        manager.cancel(fresh)?;manager.reap(fresh)?;
        Ok(())
    })();
    drop(manager);
    if pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked.map_err(|_|Error::Probe)
}


/// SAFETY: same ownership contract as manager_probe.
#[inline(never)]
pub unsafe fn quota_probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<(),Error>{
    // Minimal ELF owns three roots, two leaf tables, and five data pages.
    // Charge a new table even when mapping just one new sparse page.
    fn emit(code:&mut[u8],len:&mut usize,number:u8,address:u32,expected:i8){
        let mut bytes=[0xb8,number,0,0,0,0xbf,0,0,0,0,0xbe,1,0,0,0,0xcd,0x81,0x48,0x83,0xf8,expected as u8,0x74,2,0x0f,0x0b];
        bytes[6..10].copy_from_slice(&address.to_le_bytes());
        code[*len..*len+bytes.len()].copy_from_slice(&bytes);*len+=bytes.len();
    }
    let mut code=[0u8;256];let mut len=0;
    emit(&mut code,&mut len,8,0x80001000,0);
    emit(&mut code,&mut len,8,0x90000000,-12);
    emit(&mut code,&mut len,9,0x80001000,0);
    emit(&mut code,&mut len,8,0x90000000,0);
    emit(&mut code,&mut len,8,0x90001000,-12);
    emit(&mut code,&mut len,9,0x90000000,0);
    emit(&mut code,&mut len,8,0x90200000,0);
    let finish=[0xb8,2,0,0,0,0x31,0xff,0xcd,0x81];
    code[len..len+finish.len()].copy_from_slice(&finish);len+=finish.len();
    let mut image=[0u8;8192];fixture_into(&mut image,&code[..len]);
    let before=pool.available();let live=pool.outstanding();
    let mut manager=unsafe{Manager::<_,1,R,A>::new(pool,RoundRobin::default())};
    let checked=(||->Result<(),ManagerError>{
        for quota in [2,9]{
            if manager.spawn_limited(&image,quota)!=Err(ManagerError::Memory(Error::Capacity))||
                manager.pool.available()!=before||manager.pool.outstanding()!=live{return Err(ManagerError::Invariant);}
        }
        let task=manager.spawn_limited(&image,12)?;
        if manager.pool.outstanding()!=live+10{return Err(ManagerError::Invariant);}
        for _ in 0..64{
            manager.step(|_,_|Err(()))?;
            if manager.pool.outstanding()>live+12{return Err(ManagerError::Invariant);}
            if manager.completion(task)?.is_some(){break;}
        }
        if manager.reap(task)?!=Completion::Exit(0){return Err(ManagerError::Invariant);}
        Ok(())
    })();
    drop(manager);
    if pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked.map_err(|_|Error::Probe)
}


/// SAFETY: same ownership contract as manager_probe.
#[inline(never)]
pub unsafe fn execution_budget_probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<(),Error>{
    let before=pool.available();let live=pool.outstanding();
    let mut image=[0u8;8192];fixture_into(&mut image,&[0xeb,0xfe]);
    let mut manager=unsafe{Manager::<_,2,R,A>::new(pool,RoundRobin::default())};
    let checked=(||->Result<(),ManagerError>{
        let loop_task=manager.spawn_budgeted(&image,12,Some(2))?;
        // A separate process can complete during the looping task's budget.
        // mov edi,42; mov eax,2 (exit); int 0x81
        fixture_into(&mut image,&[0xbf,42,0,0,0,0xb8,2,0,0,0,0xcd,0x81]);
        let peer=manager.spawn_budgeted(&image,12,Some(1))?;
        let mut dispatches=0;
        for _ in 0..8{
            if manager.step(|_,_|Err(()))?==Some(loop_task){dispatches+=1;}
            if manager.completion(loop_task)?.is_some()&&manager.completion(peer)?.is_some(){break;}
        }
        if dispatches!=3||manager.reap(loop_task)?!=Completion::BudgetExhausted||
            manager.reap(peer)?!=Completion::Exit(42)||manager.pool.outstanding()!=live{
            return Err(ManagerError::Invariant);
        }
        let zero=manager.spawn_budgeted(&image,12,Some(0))?;
        if manager.step(|_,_|Err(()))?!=Some(zero)||manager.reap(zero)?!=Completion::BudgetExhausted{
            return Err(ManagerError::Invariant);
        }
        // A successful syscall consumes an entry even when no timer tick
        // occurred. A second entry must not be used to execute the exit.
        fixture_into(&mut image,&[0xb8,0,0,0,0,0xcd,0x81,0xbf,42,0,0,0,0xb8,2,0,0,0,0xcd,0x81]);
        let syscall=manager.spawn_budgeted(&image,12,Some(1))?;
        if manager.step(|_,_|Err(()))?!=Some(syscall)||manager.completion(syscall)?.is_some()||
            manager.step(|_,_|Err(()))?!=Some(syscall)||manager.reap(syscall)?!=Completion::BudgetExhausted{
            return Err(ManagerError::Invariant);
        }
        Ok(())
    })();
    drop(manager);
    if pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked.map_err(|_|Error::Probe)
}
