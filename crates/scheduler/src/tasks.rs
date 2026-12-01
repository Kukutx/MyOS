//! Scheduler and IPC share a single task lifetime and capability namespace.
//! This is a cooperative, single-owner service. The platform switches CPU
//! contexts after a block/yield/exit; no service borrow may cross that switch.
use crate::{TaskId,lifecycle::{self,Policy,Scheduler,State},ipc::{self,Endpoint,Mailboxes},deadlines::Deadlines};

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Handle{id:TaskId,endpoint:Endpoint,slot:usize}
impl Handle{pub fn id(self)->TaskId{self.id}}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Schedule(lifecycle::Error),Mail(ipc::Error),InvalidTask,NotRunning,TimeReversed}
impl From<lifecycle::Error> for Error{fn from(e:lifecycle::Error)->Self{Self::Schedule(e)}}
impl From<ipc::Error> for Error{fn from(e:ipc::Error)->Self{Self::Mail(e)}}
#[derive(Debug,PartialEq,Eq)]
pub struct SendError<T>{pub reason:Error,pub payload:T}
#[derive(Debug,PartialEq,Eq)]
pub struct Received<T>{pub sender:Handle,pub payload:T}
#[derive(Debug,PartialEq,Eq)]
pub enum Receive<T>{Message(Received<T>),Blocked}
#[derive(Debug,PartialEq,Eq)]
pub enum TimedReceive<T>{Message(Received<T>),Blocked,TimedOut}
#[derive(Clone,Copy,PartialEq,Eq)]
enum Wait{None,Message,Sleep}

pub struct TaskSystem<P,T,const N:usize,const Q:usize>{
    scheduler:Scheduler<P,N>,
    mail:Mailboxes<Received<T>,N,Q>,
    handles:[Option<Handle>;N],
    wait:[Wait;N],deadlines:Deadlines<N>,now:u64,
}
impl<P:Policy,T,const N:usize,const Q:usize> TaskSystem<P,T,N,Q>{
    pub fn new(policy:P)->Self{Self{scheduler:Scheduler::new(policy),mail:Mailboxes::new(),handles:[None;N],wait:[Wait::None;N],deadlines:Deadlines::new(),now:0}}
    fn find(&self,id:TaskId)->Option<Handle>{self.handles.iter().flatten().find(|h|h.id==id).copied()}
    fn checked(&self,handle:Handle)->Result<usize,Error>{
        if self.handles.get(handle.slot).copied().flatten()==Some(handle){Ok(handle.slot)}
        else{Err(Error::InvalidTask)}
    }
    pub fn current(&self)->Option<Handle>{self.scheduler.current_slot().and_then(|i|self.handles[i])}
    pub fn state(&self,handle:Handle)->Result<State,Error>{
        let i=self.checked(handle)?;
        self.scheduler.tasks()[i].filter(|t|t.id==handle.id).map(|t|t.state).ok_or(Error::InvalidTask)
    }
    pub fn spawn(&mut self,id:TaskId)->Result<Handle,Error>{
        if self.find(id).is_some(){return Err(lifecycle::Error::Duplicate.into());}
        if self.handles.iter().all(Option::is_some){return Err(lifecycle::Error::Full.into());}
        let endpoint=self.mail.open(id)?;
        // Opening an empty mailbox can be undone if admission fails.
        let slot=match self.scheduler.spawn_slot(id){
            Ok(i)=>i,Err(e)=>{self.mail.close(endpoint)?;return Err(e.into());}
        };
        let handle=Handle{id,endpoint,slot};self.handles[slot]=Some(handle);Ok(handle)
    }
    pub fn dispatch(&mut self)->Result<Option<Handle>,Error>{
        match self.scheduler.dispatch()?{Some(_)=>self.current().map(Some).ok_or(Error::InvalidTask),None=>Ok(None)}
    }
    pub fn yield_current(&mut self)->Result<Handle,Error>{
        let handle=self.current().ok_or(Error::NotRunning)?;
        self.scheduler.yield_current()?;Ok(handle)
    }
    pub fn exit_current(&mut self)->Result<Handle,Error>{
        let handle=self.current().ok_or(Error::NotRunning)?;
        self.scheduler.exit_current()?;
        self.deadlines.cancel(handle.slot);
        self.wait[handle.slot]=Wait::None;Ok(handle)
    }
    // Register the deadline before changing lifecycle state. A duplicate
    // or invalid registration is a rejected transition, not a panic after
    // the running task has already been removed from the scheduler.
    fn block_current(&mut self,wait:Wait,deadline:Option<u64>)->Result<(),Error>{
        let handle=self.current().ok_or(Error::NotRunning)?;
        let slot=handle.slot;
        if self.wait[slot]!=Wait::None||self.deadlines.scheduled(slot){
            return Err(lifecycle::Error::InvalidTransition.into());
        }
        if let Some(at)=deadline{
            self.deadlines.try_insert(slot,at).map_err(|_|lifecycle::Error::InvalidTransition)?;
        }
        if let Err(e)=self.scheduler.block_current(){
            if deadline.is_some(){self.deadlines.cancel(slot);}
            return Err(e.into());
        }
        self.wait[slot]=wait;Ok(())
    }
    /// Source identity is derived from the running task, not caller input.
    /// Successful delivery wakes a blocked receiver. Rejected sends return T.
    pub fn send_current(&mut self,to:Handle,payload:T)->Result<(),SendError<T>>{
        let Some(from)=self.current()else{return Err(SendError{reason:Error::NotRunning,payload});};
        let state=match self.state(to){
            Ok(State::Exited)=>return Err(SendError{reason:Error::InvalidTask,payload}),
            Ok(state)=>state,
            Err(reason)=>return Err(SendError{reason,payload}),
        };
        let message=Received{sender:from,payload};
        if let Err(e)=self.mail.send(from.endpoint,to.endpoint,message){
            return Err(SendError{reason:e.reason.into(),payload:e.payload.payload});
        }
        // A message wakes message waiters, not unrelated timer sleeps.
        // No external scheduler mutation can invalidate the transition.
        if state==State::Blocked&&self.wait[to.slot]==Wait::Message{
            self.deadlines.cancel(to.slot);self.wait[to.slot]=Wait::None;
            let result=self.scheduler.wake_slot(to.slot,to.id);
            debug_assert_eq!(result,Ok(()));
        }
        Ok(())
    }
    pub fn try_receive_current(&mut self)->Result<Received<T>,Error>{
        let handle=self.current().ok_or(Error::NotRunning)?;
        Ok(self.mail.receive(handle.endpoint)?.payload)
    }
    /// Empty check and blocking transition use the same exclusive borrow,
    /// so a successful send cannot be lost between the two operations.
    pub fn receive_or_block(&mut self)->Result<Receive<T>,Error>{
        match self.try_receive_current(){
            Ok(message)=>Ok(Receive::Message(message)),
            Err(Error::Mail(ipc::Error::Empty))=>{
                self.block_current(Wait::Message,None)?;Ok(Receive::Blocked)
            }
            Err(e)=>Err(e),
        }
    }
    /// Current monotonic time in caller-defined ticks, initially zero.
    pub fn now(&self)->u64{self.now}
    pub fn next_deadline(&self)->Option<u64>{self.deadlines.next()}
    /// Advance the clock and wake only tasks whose deadlines have expired.
    /// No time source or CPU-specific interrupt dependency is embedded here.
    pub fn advance_time(&mut self,now:u64)->Result<usize,Error>{
        if now<self.now{return Err(Error::TimeReversed);}
        self.now=now;let mut woken=0;
        while let Some(slot)=self.deadlines.pop_due(now){
            let handle=self.handles[slot].ok_or(Error::InvalidTask)?;
            self.scheduler.wake_slot(slot,handle.id)?;
            self.wait[slot]=Wait::None;woken+=1;
        }
        Ok(woken)
    }
    /// Return true if the running task was blocked. A past deadline is a no-op.
    pub fn sleep_until(&mut self,deadline:u64)->Result<bool,Error>{
        if self.current().is_none(){return Err(Error::NotRunning);}
        if deadline<=self.now{return Ok(false);}
        self.block_current(Wait::Sleep,Some(deadline))?;Ok(true)
    }
    /// Check the mailbox first, then time out or atomically block. On resume,
    /// call again with the same absolute deadline; already queued data wins.
    pub fn receive_until(&mut self,deadline:u64)->Result<TimedReceive<T>,Error>{
        match self.try_receive_current(){
            Ok(message)=>Ok(TimedReceive::Message(message)),
            Err(Error::Mail(ipc::Error::Empty))=>{
                if deadline<=self.now{return Ok(TimedReceive::TimedOut);}
                self.block_current(Wait::Message,Some(deadline))?;
                Ok(TimedReceive::Blocked)
            }
            Err(e)=>Err(e),
        }
    }
    /// Cancel a runnable or blocked task without discarding queued messages.
    /// The caller must not cancel the currently executing context; it must
    /// return through exit_current. Wait registration is removed atomically
    /// with the lifecycle transition and never survives slot reuse.
    pub fn cancel(&mut self,handle:Handle)->Result<(),Error>{
        let slot=self.checked(handle)?;
        self.scheduler.terminate_slot(slot,handle.id)?;
        self.deadlines.cancel(slot);
        self.wait[slot]=Wait::None;
        Ok(())
    }
    /// Exited tasks cannot receive new messages. Pending messages must be
    /// explicitly discarded on reap, or this operation leaves the task intact.
    pub fn reap(&mut self,handle:Handle,discard:bool)->Result<usize,Error>{
        let slot=self.checked(handle)?;
        if self.state(handle)?!=State::Exited{return Err(lifecycle::Error::InvalidTransition.into());}
        let (dropped,mailbox)=self.mail.detach(handle.endpoint,discard)?;
        self.scheduler.reap_slot(slot,handle.id)?;
        self.handles[slot]=None;
        // The task, wait state and endpoint are retired before destructors
        // run. A caught unwind cannot strand a task with a stale mailbox.
        drop(mailbox);
        Ok(dropped)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::lifecycle::RoundRobin;
    #[test]fn block_send_wake_and_recycled_id_keep_sender_identity(){
        let mut s=TaskSystem::<_,u32,2,2>::new(RoundRobin::default());
        let a=s.spawn(TaskId(1)).unwrap();let b=s.spawn(TaskId(2)).unwrap();
        assert_eq!(s.dispatch(),Ok(Some(a)));
        assert_eq!(s.receive_or_block(),Ok(Receive::Blocked));
        assert_eq!(s.current(),None);assert_eq!(s.state(a),Ok(State::Blocked));
        assert_eq!(s.dispatch(),Ok(Some(b)));
        s.send_current(a,42).unwrap();assert_eq!(s.state(a),Ok(State::Runnable));
        assert_eq!(s.exit_current(),Ok(b));assert_eq!(s.reap(b,false),Ok(0));
        let fresh=s.spawn(TaskId(2)).unwrap();assert_ne!(fresh,b);
        assert_eq!(s.dispatch(),Ok(Some(a)));
        assert_eq!(s.try_receive_current(),Ok(Received{sender:b,payload:42}));
        assert_eq!(s.send_current(b,9),Err(SendError{reason:Error::InvalidTask,payload:9}));
        s.send_current(fresh,10).unwrap();
    }
    #[test]fn rejected_wait_registration_preserves_running_task_and_existing_deadline(){
        let mut s=TaskSystem::<_,u32,2,1>::new(RoundRobin::default());
        let a=s.spawn(TaskId(1)).unwrap();let b=s.spawn(TaskId(2)).unwrap();
        assert_eq!(s.dispatch(),Ok(Some(a)));
        // Inject an inconsistent registration at the private state boundary.
        s.deadlines.try_insert(a.slot,50).unwrap();
        let err=Error::Schedule(lifecycle::Error::InvalidTransition);
        assert_eq!(s.sleep_until(100),Err(err));
        assert_eq!(s.receive_until(100),Err(err));
        assert_eq!(s.receive_or_block(),Err(err));
        assert_eq!(s.current(),Some(a));assert_eq!(s.state(a),Ok(State::Running));
        assert_eq!(s.next_deadline(),Some(50));assert!(s.wait[a.slot]==Wait::None);
        assert!(s.deadlines.cancel(a.slot));
        assert_eq!(s.sleep_until(10),Ok(true));
        assert_eq!(s.dispatch(),Ok(Some(b)));
        assert_eq!(s.advance_time(10),Ok(1));assert_eq!(s.state(a),Ok(State::Runnable));
        // Exit also retires a residual registration before slot reuse.
        s.deadlines.try_insert(b.slot,100).unwrap();
        assert_eq!(s.exit_current(),Ok(b));assert_eq!(s.next_deadline(),None);
        assert_eq!(s.reap(b,false),Ok(0));
        let next=s.spawn(TaskId(2)).unwrap();
        assert_eq!(s.advance_time(u64::MAX),Ok(0));assert_eq!(s.state(next),Ok(State::Runnable));
    }
    #[test]fn timed_receive_and_sleep_have_distinct_wake_reasons(){
        let mut s=TaskSystem::<_,u32,3,2>::new(RoundRobin::default());
        let a=s.spawn(TaskId(1)).unwrap();let b=s.spawn(TaskId(2)).unwrap();let c=s.spawn(TaskId(3)).unwrap();
        assert_eq!(s.dispatch(),Ok(Some(a)));
        assert_eq!(s.receive_until(10),Ok(TimedReceive::Blocked));
        assert_eq!(s.dispatch(),Ok(Some(b)));
        assert_eq!(s.sleep_until(20),Ok(true));
        assert_eq!(s.dispatch(),Ok(Some(c)));
        s.send_current(b,9).unwrap();
        assert_eq!(s.state(b),Ok(State::Blocked));
        s.send_current(a,8).unwrap();
        assert_eq!(s.state(a),Ok(State::Runnable));assert_eq!(s.next_deadline(),Some(20));
        assert_eq!(s.advance_time(10),Ok(0));
        assert_eq!(s.advance_time(9),Err(Error::TimeReversed));assert_eq!(s.now(),10);
        assert_eq!(s.yield_current(),Ok(c));assert_eq!(s.dispatch(),Ok(Some(a)));
        assert_eq!(s.receive_until(10),Ok(TimedReceive::Message(Received{sender:c,payload:8})));
        assert_eq!(s.receive_until(10),Ok(TimedReceive::TimedOut));
        assert_eq!(s.receive_until(15),Ok(TimedReceive::Blocked));
        assert_eq!(s.next_deadline(),Some(15));assert_eq!(s.advance_time(20),Ok(2));
        assert_eq!(s.next_deadline(),None);
        assert_eq!(s.dispatch(),Ok(Some(b)));
        assert_eq!(s.sleep_until(20),Ok(false));
        assert_eq!(s.try_receive_current(),Ok(Received{sender:c,payload:9}));
        assert_eq!(s.yield_current(),Ok(b));assert_eq!(s.dispatch(),Ok(Some(c)));
        assert_eq!(s.yield_current(),Ok(c));assert_eq!(s.dispatch(),Ok(Some(a)));
        assert_eq!(s.receive_until(15),Ok(TimedReceive::TimedOut));
        assert_eq!(s.exit_current(),Ok(a));assert_eq!(s.reap(a,false),Ok(0));
        let new=s.spawn(TaskId(1)).unwrap();
        assert_eq!(s.advance_time(u64::MAX),Ok(0));assert_eq!(s.state(new),Ok(State::Runnable));
    }
    #[test]fn cancellation_releases_waits_without_losing_queued_ownership(){
        #[derive(Debug,PartialEq,Eq)]
        struct Owned([u8;6]);
        let mut s=TaskSystem::<_,Owned,3,2>::new(RoundRobin::default());
        let a=s.spawn(TaskId(1)).unwrap();let b=s.spawn(TaskId(2)).unwrap();let c=s.spawn(TaskId(3)).unwrap();
        assert_eq!(s.dispatch(),Ok(Some(a)));
        assert_eq!(s.cancel(a),Err(Error::Schedule(lifecycle::Error::InvalidTransition)));
        assert_eq!(s.receive_until(10),Ok(TimedReceive::Blocked));
        assert_eq!(s.dispatch(),Ok(Some(b)));
        assert_eq!(s.sleep_until(20),Ok(true));
        assert_eq!(s.dispatch(),Ok(Some(c)));
        s.send_current(b,Owned(*b"queued")).unwrap();
        assert_eq!(s.next_deadline(),Some(10));
        assert_eq!(s.cancel(a),Ok(()));assert_eq!(s.next_deadline(),Some(20));
        assert_eq!(s.cancel(b),Ok(()));assert_eq!(s.next_deadline(),None);
        assert_eq!(s.state(a),Ok(State::Exited));assert_eq!(s.state(b),Ok(State::Exited));
        assert_eq!(s.cancel(b),Err(Error::Schedule(lifecycle::Error::InvalidTransition)));
        assert_eq!(s.reap(b,false),Err(Error::Mail(ipc::Error::PendingMessages)));
        assert_eq!(s.reap(a,false),Ok(0));assert_eq!(s.reap(b,true),Ok(1));
        let next=s.spawn(TaskId(1)).unwrap();
        assert_eq!(s.cancel(a),Err(Error::InvalidTask));
        assert_eq!(s.advance_time(u64::MAX),Ok(0));
        assert_eq!(s.state(next),Ok(State::Runnable));
        assert_eq!(s.current(),Some(c));
        assert_eq!(s.cancel(next),Ok(()));assert_eq!(s.reap(next,false),Ok(0));
        assert_eq!(s.yield_current(),Ok(c));assert_eq!(s.dispatch(),Ok(Some(c)));
    }
    #[test]fn indexed_handles_reject_foreign_and_reused_slots(){
        let mut a=TaskSystem::<_,u32,2,1>::new(RoundRobin::default());
        let mut b=TaskSystem::<_,u32,2,1>::new(RoundRobin::default());
        let old=a.spawn(TaskId(1)).unwrap();let foreign=b.spawn(TaskId(1)).unwrap();
        assert_eq!(old.slot,foreign.slot);
        assert_eq!(a.state(foreign),Err(Error::InvalidTask));
        assert_eq!(a.dispatch(),Ok(Some(old)));
        assert_eq!(a.send_current(foreign,7),Err(SendError{reason:Error::InvalidTask,payload:7}));
        assert_eq!(a.exit_current(),Ok(old));assert_eq!(a.reap(old,false),Ok(0));
        let next=a.spawn(TaskId(1)).unwrap();assert_eq!(old.slot,next.slot);
        assert_ne!(old,next);assert_eq!(a.state(old),Err(Error::InvalidTask));
        assert_eq!(a.dispatch(),Ok(Some(next)));assert_eq!(a.current(),Some(next));
    }
    #[test]fn payload_destructor_unwind_does_not_strand_task_lifetime(){
        extern crate std;
        use std::panic::{catch_unwind,AssertUnwindSafe};
        #[derive(Debug)]
        struct Payload(bool);
        impl Drop for Payload{
            fn drop(&mut self){if self.0{panic!("injected payload destructor failure");}}
        }
        let mut s=TaskSystem::<_,Payload,2,2>::new(RoundRobin::default());
        let a=s.spawn(TaskId(1)).unwrap();let b=s.spawn(TaskId(2)).unwrap();
        assert_eq!(s.dispatch(),Ok(Some(a)));
        s.send_current(b,Payload(true)).unwrap();
        s.cancel(b).unwrap();
        assert_eq!(s.reap(b,false),Err(Error::Mail(ipc::Error::PendingMessages)));
        assert!(catch_unwind(AssertUnwindSafe(||s.reap(b,true))).is_err());
        assert_eq!(s.state(b),Err(Error::InvalidTask));
        let next=s.spawn(TaskId(2)).unwrap();assert_ne!(next,b);
        s.send_current(next,Payload(false)).unwrap();
        s.yield_current().unwrap();
        assert_eq!(s.dispatch(),Ok(Some(next)));
        assert!(!s.try_receive_current().unwrap().payload.0);
    }
    #[test]fn exit_reap_and_failed_send_preserve_ownership(){
        let mut s=TaskSystem::<_,u32,2,1>::new(RoundRobin::default());
        let a=s.spawn(TaskId(1)).unwrap();let b=s.spawn(TaskId(2)).unwrap();
        assert_eq!(s.dispatch(),Ok(Some(a)));
        s.send_current(b,1).unwrap();
        assert_eq!(s.send_current(b,2),Err(SendError{reason:Error::Mail(ipc::Error::Full),payload:2}));
        assert_eq!(s.yield_current(),Ok(a));assert_eq!(s.dispatch(),Ok(Some(b)));
        assert_eq!(s.exit_current(),Ok(b));
        assert_eq!(s.reap(b,false),Err(Error::Mail(ipc::Error::PendingMessages)));
        assert_eq!(s.state(b),Ok(State::Exited));assert_eq!(s.dispatch(),Ok(Some(a)));
        assert_eq!(s.send_current(b,3),Err(SendError{reason:Error::InvalidTask,payload:3}));
        assert_eq!(s.reap(b,true),Ok(1));assert_eq!(s.state(b),Err(Error::InvalidTask));
    }
}
