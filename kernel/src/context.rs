//! Cooperative, single-CPU kernel contexts. Interrupts stay disabled while switching.
//! No address-space switch, preemption, FPU state or user-mode support.
use core::{ptr::addr_of_mut,sync::atomic::{AtomicUsize,Ordering}};
use myos_scheduler::{TaskId,lifecycle::{Scheduler,RoundRobin}};
#[repr(C)]
struct Context{sp:usize}
#[repr(align(16))]
struct Stack([u8;16384]);
static mut MAIN:Context=Context{sp:0};
static mut A:Context=Context{sp:0};
static mut B:Context=Context{sp:0};
static mut STACK_A:Stack=Stack([0;16384]);
static mut STACK_B:Stack=Stack([0;16384]);
static A_PHASE:AtomicUsize=AtomicUsize::new(0);
static B_PHASE:AtomicUsize=AtomicUsize::new(0);
extern "C"{fn myos_context_switch(old:*mut Context,new:*const Context);}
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
    unsafe{myos_context_switch(context,addr_of_mut!(MAIN));}
}
fn task(context:*mut Context,phase:&AtomicUsize,seed:usize)->!{
    let mut local=seed;
    for n in 1..=3{
        local=local.wrapping_mul(3).wrapping_add(n);
        phase.store(n,Ordering::Release);
        // SAFETY: this task owns its running context; MAIN is suspended.
        unsafe{back(context);}
    }
    // A resumed task must retain its computation across all three switches.
    let expected=((seed*3+1)*3+2)*3+3;
    phase.store(if local==expected{4}else{usize::MAX},Ordering::Release);
    unsafe{back(context);}
    crate::halt()
}
extern "C" fn task_a()->!{task(addr_of_mut!(A),&A_PHASE,7)}
extern "C" fn task_b()->!{task(addr_of_mut!(B),&B_PHASE,11)}
/// SAFETY: call once on boot CPU, with interrupts disabled. No concurrent access to contexts.
pub unsafe fn probe()->bool{
    unsafe{prepare(addr_of_mut!(A),addr_of_mut!(STACK_A),task_a);prepare(addr_of_mut!(B),addr_of_mut!(STACK_B),task_b);}
    let mut scheduler=Scheduler::<_,2>::new(RoundRobin::default());
    let a=TaskId(1);let b=TaskId(2);
    if scheduler.spawn(a).is_err()||scheduler.spawn(b).is_err(){return false;}
    for round in 1..=4{
        for expected in [a,b]{
            if scheduler.dispatch()!=Ok(Some(expected)){return false;}
            let (ctx,phase)=if expected==a{(addr_of_mut!(A),&A_PHASE)}else{(addr_of_mut!(B),&B_PHASE)};
            unsafe{myos_context_switch(addr_of_mut!(MAIN),ctx);}
            if phase.load(Ordering::Acquire)!=round{return false;}
            if round==4{
                if scheduler.exit_current()!=Ok(expected)||scheduler.reap(expected).is_err(){return false;}
            }else if scheduler.yield_current()!=Ok(expected){return false;}
        }
    }
    scheduler.dispatch()==Ok(None)
}
