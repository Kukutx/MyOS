//! Cooperative, single-CPU kernel contexts. Interrupts stay disabled while switching.
//! No address-space switch, preemption, FPU state or user-mode support.
use core::{ptr::addr_of_mut,sync::atomic::{AtomicUsize,Ordering}};
use heimdall_scheduler::{TaskId,lifecycle::RoundRobin,tasks::{TaskSystem,Handle,Received,Error},ipc};
#[repr(C)]
struct Context{sp:usize}
#[repr(align(16))]
struct Stack([u8;16384]);
static mut MAIN:Context=Context{sp:0};
static mut A:Context=Context{sp:0};
static mut B:Context=Context{sp:0};
static mut STACK_A:Stack=Stack([0;16384]);
static mut STACK_B:Stack=Stack([0;16384]);
type System=TaskSystem<RoundRobin,u32,2,2>;
static mut SYSTEM:Option<System>=None;
static mut ENDPOINTS:Option<(Handle,Handle)>=None;
/// SAFETY: single boot CPU; closure must finish before switching context.
unsafe fn with_system<R>(f:impl FnOnce(&mut System)->R)->Option<R>{
    unsafe{(&mut *addr_of_mut!(SYSTEM)).as_mut().map(f)}
}
/// SAFETY: single boot CPU, interrupts disabled, no borrow across a context switch.
unsafe fn exchange(leader:bool,n:u32)->bool{
    let Some((a,b))=(unsafe{core::ptr::addr_of!(ENDPOINTS).read()})else{return false;};
    unsafe{with_system(|system|{
        if leader{
            if n>1 && system.try_receive_current()!=Ok(Received{sender:b,payload:10+n-1}){return false;}
            n==4||system.send_current(b,n).is_ok()
        }else{
            if n==4{return system.try_receive_current()==Err(Error::Mail(ipc::Error::Empty));}
            system.try_receive_current()==Ok(Received{sender:a,payload:n})&&system.send_current(a,10+n).is_ok()
        }
    })}.unwrap_or(false)
}
static A_PHASE:AtomicUsize=AtomicUsize::new(0);
static B_PHASE:AtomicUsize=AtomicUsize::new(0);
extern "C"{fn heimdall_context_switch(old:*mut Context,new:*const Context);}
/// SAFETY: context and stack are exclusively owned static allocations; no previous context is live.
unsafe fn prepare(context:*mut Context,stack:*mut Stack,entry:extern "C" fn()->!){
    // Six saved registers, then return address. Entry must see RSP mod 16 == 8.
    unsafe{
        let top=core::ptr::addr_of_mut!((*stack).0).cast::<u8>().add(16384) as usize;
        let sp=(top-64) as *mut usize;
        for i in 0..6{sp.add(i).write(0);}
        sp.add(6).write(entry as usize);
        sp.add(7).write(0);
        context.write(Context{sp:sp as usize});
    }
}
/// SAFETY: only the running context switches; all context objects remain live.
unsafe fn back(context:*mut Context){
    unsafe{heimdall_context_switch(context,addr_of_mut!(MAIN));}
}
fn task(context:*mut Context,phase:&AtomicUsize,seed:usize,leader:bool)->!{
    let mut local=seed;
    for n in 1..=3{
        local=local.wrapping_mul(3).wrapping_add(n);
        let ok=unsafe{exchange(leader,n as u32)};
        phase.store(if ok{n}else{usize::MAX},Ordering::Release);
        // SAFETY: this task owns its running context; MAIN is suspended.
        unsafe{back(context);}
    }
    // A resumed task must retain its computation across all three switches.
    let expected=((seed*3+1)*3+2)*3+3;
    phase.store(if local==expected && unsafe{exchange(leader,4)}{4}else{usize::MAX},Ordering::Release);
    unsafe{back(context);}
    crate::halt()
}
extern "C" fn task_a()->!{task(addr_of_mut!(A),&A_PHASE,7,true)}
extern "C" fn task_b()->!{task(addr_of_mut!(B),&B_PHASE,11,false)}
/// SAFETY: call once on boot CPU, with interrupts disabled. No concurrent access to contexts.
pub unsafe fn probe()->bool{
    unsafe{prepare(addr_of_mut!(A),addr_of_mut!(STACK_A),task_a);prepare(addr_of_mut!(B),addr_of_mut!(STACK_B),task_b);}
    let mut system=System::new(RoundRobin::default());
    let (Ok(a),Ok(b))=(system.spawn(TaskId(1)),system.spawn(TaskId(2)))else{return false;};
    unsafe{addr_of_mut!(ENDPOINTS).write(Some((a,b)));addr_of_mut!(SYSTEM).write(Some(system));}
    for round in 1..=4{
        for expected in [a,b]{
            if unsafe{with_system(|system|system.dispatch())}!=Some(Ok(Some(expected))){return false;}
            let (ctx,phase)=if expected==a{(addr_of_mut!(A),&A_PHASE)}else{(addr_of_mut!(B),&B_PHASE)};
            unsafe{heimdall_context_switch(addr_of_mut!(MAIN),ctx);}
            if phase.load(Ordering::Acquire)!=round{return false;}
            if round==4{
                if unsafe{with_system(|system|system.exit_current()==Ok(expected)&&system.reap(expected,false)==Ok(0))}!=Some(true){return false;}
            }else if unsafe{with_system(|system|system.yield_current())}!=Some(Ok(expected)){return false;}
        }
    }
    (unsafe{with_system(|system|system.dispatch())})==Some(Ok(None))
}
