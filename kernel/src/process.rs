//! A loaded user process owns its address space and saved CPU context.
//! Every system call returns through the dispatcher on the kernel root.
use crate::{address_space::{self,Space,Error},user::{Context,Exit}};
use heimdall_memory::pool::FramePool;
use heimdall_executable::abi::{self,Call};
use heimdall_hal::Clock;
#[derive(Debug,PartialEq,Eq)]
enum Event{Syscall,Yielded,Preempted,Exited(u64),Fault(Exit)}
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
    fn destroy<const R:usize,const A:usize>(mut self,pool:&mut FramePool<R,A>)->Result<(),Error>{self.space.clear(pool)}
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
