//! Cooperative, single-CPU kernel contexts. Interrupts stay disabled while switching.
//! No address-space switch, preemption, FPU state or user-mode support.
use core::{ptr::addr_of_mut,sync::atomic::{AtomicUsize,Ordering}};
use heimdall_scheduler::{TaskId,lifecycle::{RoundRobin,State},tasks::{TaskSystem,Handle,Received,Receive,TimedReceive}};
#[repr(C)]
struct Context{sp:usize}
// A dedicated, unmapped lower page catches ordinary downward stack
// overflow. Never create a reference covering the guard and stack together.
#[repr(C,align(4096))]
struct Stack{guard:[u8;4096],bytes:[u8;16384]}
static mut MAIN:Context=Context{sp:0};
static mut A:Context=Context{sp:0};
static mut B:Context=Context{sp:0};
static mut STACK_A:Stack=Stack{guard:[0;4096],bytes:[0;16384]};
static mut STACK_B:Stack=Stack{guard:[0;4096],bytes:[0;16384]};
pub fn guard_pages()->[u64;2]{
    // SAFETY: address calculation only, no reads or references.
    unsafe{[core::ptr::addr_of_mut!((*addr_of_mut!(STACK_A)).guard) as u64,
            core::ptr::addr_of_mut!((*addr_of_mut!(STACK_B)).guard) as u64]}
}
type System=TaskSystem<RoundRobin,u32,2,2>;
static mut SYSTEM:Option<System>=None;
static mut ENDPOINTS:Option<(Handle,Handle)>=None;
/// SAFETY: single boot CPU; closure must finish before switching context.
unsafe fn with_system<R>(f:impl FnOnce(&mut System)->R)->Option<R>{
    unsafe{(&mut *addr_of_mut!(SYSTEM)).as_mut().map(f)}
}
static A_PHASE:AtomicUsize=AtomicUsize::new(0);
static B_PHASE:AtomicUsize=AtomicUsize::new(0);
extern "C"{fn heimdall_context_switch(old:*mut Context,new:*const Context);}
/// SAFETY: context and stack are exclusively owned static allocations; no previous context is live.
unsafe fn prepare(context:*mut Context,stack:*mut Stack,entry:extern "C" fn()->!){
    // Six saved registers, then return address. Entry must see RSP mod 16 == 8.
    unsafe{
        let top=core::ptr::addr_of_mut!((*stack).bytes).cast::<u8>().add(16384) as usize;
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
/// A blocked receiver has already relinquished scheduler ownership before
/// the hardware switch. No system borrow is live when switching stacks.
fn receive(context:*mut Context)->Option<Received<u32>>{
    loop{
        match unsafe{with_system(|s|s.receive_or_block())}{
            Some(Ok(Receive::Message(message)))=>return Some(message),
            Some(Ok(Receive::Blocked))=>unsafe{back(context)},
            _=>return None,
        }
    }
}
fn send(to:Handle,payload:u32)->bool{
    unsafe{with_system(|s|s.send_current(to,payload))}.is_some_and(|r|r.is_ok())
}
fn yield_task(context:*mut Context)->bool{
    if !unsafe{with_system(|s|s.yield_current())}.is_some_and(|r|r.is_ok()){return false;}
    unsafe{back(context);}
    true
}
fn exit_task(context:*mut Context,phase:&AtomicUsize,success:bool)->!{
    if !success{phase.store(usize::MAX,Ordering::Release);}
    if unsafe{with_system(|s|s.exit_current())}.is_some_and(|r|r.is_ok()){
        unsafe{back(context);}
    }
    crate::halt()
}
fn exchange(context:*mut Context,leader:bool,n:u32)->bool{
    let Some((a,b))=(unsafe{core::ptr::addr_of!(ENDPOINTS).read()})else{return false;};
    if leader{
        send(b,n)&&receive(context)==Some(Received{sender:b,payload:10+n})
    }else{
        receive(context)==Some(Received{sender:a,payload:n})&&send(a,10+n)
    }
}
fn deadline_after(ticks:u64)->Option<u64>{
    unsafe{with_system(|s|s.now())}?.checked_add(ticks)
}
fn sleep(context:*mut Context)->bool{
    let Some(deadline)=deadline_after(2)else{return false;};
    if unsafe{with_system(|s|s.sleep_until(deadline))}!=Some(Ok(true)){return false;}
    unsafe{back(context);}
    (unsafe{with_system(|s|s.now()>=deadline)})==Some(true)
}
fn timeout(context:*mut Context)->bool{
    let Some(deadline)=deadline_after(2)else{return false;};
    if unsafe{with_system(|s|s.receive_until(deadline))}!=Some(Ok(TimedReceive::Blocked)){return false;}
    unsafe{back(context);}
    (unsafe{with_system(|s|s.receive_until(deadline))})==Some(Ok(TimedReceive::TimedOut))
}
fn task(context:*mut Context,phase:&AtomicUsize,seed:usize,leader:bool)->!{
    let mut local=seed;
    for n in 1..=3{
        local=local.wrapping_mul(3).wrapping_add(n);
        if !exchange(context,leader,n as u32){exit_task(context,phase,false);}
        phase.store(n,Ordering::Release);
        // Only the responder yields explicitly. The requester blocks while
        // waiting for its reply, exercising wake-up on a real suspended stack.
        if !leader&&!yield_task(context){exit_task(context,phase,false);}
    }
    if leader{
        if !sleep(context){exit_task(context,phase,false);}
        phase.store(4,Ordering::Release);
        if !timeout(context){exit_task(context,phase,false);}
        phase.store(5,Ordering::Release);
    }
    let expected=((seed*3+1)*3+2)*3+3;
    exit_task(context,phase,local==expected)
}
extern "C" fn task_a()->!{task(addr_of_mut!(A),&A_PHASE,7,true)}
extern "C" fn task_b()->!{task(addr_of_mut!(B),&B_PHASE,11,false)}
/// SAFETY: call once on boot CPU, with interrupts disabled. No concurrent access to contexts.
pub unsafe fn probe()->bool{
    unsafe{prepare(addr_of_mut!(A),addr_of_mut!(STACK_A),task_a);prepare(addr_of_mut!(B),addr_of_mut!(STACK_B),task_b);}
    let mut system=System::new(RoundRobin::default());
    let (Ok(a),Ok(b))=(system.spawn(TaskId(1)),system.spawn(TaskId(2)))else{return false;};
    unsafe{addr_of_mut!(ENDPOINTS).write(Some((a,b)));addr_of_mut!(SYSTEM).write(Some(system));}
    let mut blocks=0;
    let mut exits=0;let mut idle=0;
    let clock=crate::interrupts::PitClock;
    // The dispatcher advances monotonic time only from the platform clock.
    // Idle interrupts run on the bootstrap stack, never during a switch.
    for _ in 0..32{
        if !unsafe{with_system(|s|s.advance_time(clock.ticks()))}.is_some_and(|r|r.is_ok()){return false;}
        let selected=unsafe{with_system(|s|s.dispatch())};
        let Some(Ok(Some(handle)))=selected else{
            if selected!=Some(Ok(None)){return false;}
            if unsafe{with_system(|s|s.next_deadline())}.flatten().is_some(){
                idle+=1;unsafe{clock.wait_tick();}continue;
            }
            return blocks==5&&exits==2&&idle>=2&&
                A_PHASE.load(Ordering::Acquire)==5&&B_PHASE.load(Ordering::Acquire)==3;
        };
        let (ctx,phase)=if handle==a{(addr_of_mut!(A),&A_PHASE)}else if handle==b{(addr_of_mut!(B),&B_PHASE)}else{return false;};
        unsafe{heimdall_context_switch(addr_of_mut!(MAIN),ctx);}
        if phase.load(Ordering::Acquire)==usize::MAX{return false;}
        match unsafe{with_system(|s|s.state(handle))}{
            Some(Ok(State::Blocked)) if handle==a=>{blocks+=1;}
            Some(Ok(State::Runnable)) if handle==b=>{},
            Some(Ok(State::Exited))=>{
                if unsafe{with_system(|s|s.reap(handle,false))}!=Some(Ok(0)){return false;}
                exits+=1;
            }
            _=>return false,
        }
    }
    false
}
