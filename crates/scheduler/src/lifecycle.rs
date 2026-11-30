//! Policy-independent task lifecycle; does not switch CPU contexts.
use crate::TaskId;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum State{Runnable,Running,Blocked,Exited}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Task{pub id:TaskId,pub state:State}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Full,Duplicate,Unknown,InvalidTransition,InvalidSelection,AlreadyRunning}
pub trait Policy{
    fn select(&mut self,tasks:&[Option<Task>])->Option<TaskId>;
    /// Policies may return the selected slot directly to avoid a second scan.
    /// Existing ID-based policies retain their validation behavior.
    fn select_slot(&mut self,tasks:&[Option<Task>])->Result<Option<usize>,Error>{
        match self.select(tasks){
            None=>Ok(None),
            Some(id)=>tasks.iter().position(|t|t.is_some_and(|t|t.id==id)).map(Some).ok_or(Error::InvalidSelection),
        }
    }
}
#[derive(Default)]
pub struct RoundRobin{cursor:usize}
impl Policy for RoundRobin{
    fn select(&mut self,tasks:&[Option<Task>])->Option<TaskId>{
        self.select_slot(tasks).ok().flatten().and_then(|i|tasks[i].map(|t|t.id))
    }
    fn select_slot(&mut self,tasks:&[Option<Task>])->Result<Option<usize>,Error>{
        if tasks.is_empty(){return Ok(None);}
        self.cursor%=tasks.len();
        for _ in 0..tasks.len(){
            let i=self.cursor;self.cursor=(i+1)%tasks.len();
            if tasks[i].is_some_and(|t|t.state==State::Runnable){return Ok(Some(i));}
        }
        Ok(None)
    }
}
pub struct Scheduler<P,const N:usize>{tasks:[Option<Task>;N],policy:P,current:Option<usize>}
impl<P:Policy,const N:usize> Scheduler<P,N>{
    pub fn new(policy:P)->Self{Self{tasks:[None;N],policy,current:None}}
    fn index(&self,id:TaskId)->Result<usize,Error>{self.tasks.iter().position(|t|t.is_some_and(|t|t.id==id)).ok_or(Error::Unknown)}
    pub fn tasks(&self)->&[Option<Task>]{&self.tasks}
    pub fn current(&self)->Option<TaskId>{self.current.and_then(|i|self.tasks[i].map(|t|t.id))}
    pub fn current_slot(&self)->Option<usize>{self.current}
    pub fn spawn(&mut self,id:TaskId)->Result<(),Error>{self.spawn_slot(id).map(|_|())}
    pub(crate) fn spawn_slot(&mut self,id:TaskId)->Result<usize,Error>{
        if self.index(id).is_ok(){return Err(Error::Duplicate);}
        let i=self.tasks.iter().position(Option::is_none).ok_or(Error::Full)?;
        self.tasks[i]=Some(Task{id,state:State::Runnable});Ok(i)
    }
    pub fn dispatch(&mut self)->Result<Option<TaskId>,Error>{
        if self.current.is_some(){return Err(Error::AlreadyRunning);}
        let Some(i)=self.policy.select_slot(&self.tasks)?else{return Ok(None);};
        let t=self.tasks.get_mut(i).and_then(Option::as_mut).ok_or(Error::InvalidSelection)?;
        if t.state!=State::Runnable{return Err(Error::InvalidSelection);}
        t.state=State::Running;self.current=Some(i);Ok(Some(t.id))
    }
    fn stop_current(&mut self,next:State)->Result<TaskId,Error>{
        let i=self.current.ok_or(Error::InvalidTransition)?;
        let t=self.tasks[i].as_mut().ok_or(Error::Unknown)?;
        if t.state!=State::Running{return Err(Error::InvalidTransition);}
        t.state=next;self.current=None;Ok(t.id)
    }
    pub fn yield_current(&mut self)->Result<TaskId,Error>{self.stop_current(State::Runnable)}
    pub fn block_current(&mut self)->Result<TaskId,Error>{self.stop_current(State::Blocked)}
    pub fn exit_current(&mut self)->Result<TaskId,Error>{self.stop_current(State::Exited)}
    pub fn wake(&mut self,id:TaskId)->Result<(),Error>{
        let i=self.index(id)?;self.wake_slot(i,id)
    }
    pub fn wake_slot(&mut self,i:usize,id:TaskId)->Result<(),Error>{
        let t=self.tasks.get_mut(i).and_then(Option::as_mut).filter(|t|t.id==id).ok_or(Error::Unknown)?;
        if t.state!=State::Blocked{return Err(Error::InvalidTransition);}
        t.state=State::Runnable;Ok(())
    }
    /// Terminate a non-running task. The resource owner must separately
    /// release any wait registration before reaping it.
    pub fn terminate(&mut self,id:TaskId)->Result<(),Error>{
        let i=self.index(id)?;self.terminate_slot(i,id)
    }
    /// Slot-aware termination for a validated external lifetime owner.
    pub fn terminate_slot(&mut self,i:usize,id:TaskId)->Result<(),Error>{
        let task=self.tasks.get_mut(i).and_then(Option::as_mut).filter(|t|t.id==id).ok_or(Error::Unknown)?;
        if !matches!(task.state,State::Runnable|State::Blocked){return Err(Error::InvalidTransition);}
        task.state=State::Exited;Ok(())
    }
    pub fn reap(&mut self,id:TaskId)->Result<(),Error>{
        let i=self.index(id)?;self.reap_slot(i,id)
    }
    pub(crate) fn reap_slot(&mut self,i:usize,id:TaskId)->Result<(),Error>{
        let t=self.tasks.get_mut(i).ok_or(Error::Unknown)?;
        if !t.is_some_and(|t|t.id==id&&t.state==State::Exited){return Err(Error::InvalidTransition);}
        *t=None;Ok(())
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn lifecycle(){
        let mut s=Scheduler::<_,2>::new(RoundRobin::default());let a=TaskId(1);let b=TaskId(2);
        s.spawn(a).unwrap();s.spawn(b).unwrap();assert_eq!(s.dispatch(),Ok(Some(a)));
        assert_eq!(s.dispatch(),Err(Error::AlreadyRunning));s.block_current().unwrap();
        assert_eq!(s.dispatch(),Ok(Some(b)));s.yield_current().unwrap();s.wake(a).unwrap();
        assert_eq!(s.dispatch(),Ok(Some(a)));s.exit_current().unwrap();s.reap(a).unwrap();
        assert_eq!(s.dispatch(),Ok(Some(b)));assert_eq!(s.wake(b),Err(Error::InvalidTransition));
    }
    #[test]fn termination_cannot_remove_running_or_unknown_tasks(){
        let mut s=Scheduler::<_,2>::new(RoundRobin::default());
        let a=TaskId(1);let b=TaskId(2);
        s.spawn(a).unwrap();s.spawn(b).unwrap();s.dispatch().unwrap();
        assert_eq!(s.terminate(a),Err(Error::InvalidTransition));
        assert_eq!(s.terminate(TaskId(3)),Err(Error::Unknown));
        assert_eq!(s.terminate_slot(1,a),Err(Error::Unknown));
        assert_eq!(s.terminate_slot(usize::MAX,b),Err(Error::Unknown));
        s.terminate_slot(1,b).unwrap();assert_eq!(s.terminate(b),Err(Error::InvalidTransition));
        s.block_current().unwrap();s.terminate(a).unwrap();
        assert_eq!(s.dispatch(),Ok(None));s.reap(a).unwrap();s.reap(b).unwrap();
    }
    struct BadSlot;
    impl Policy for BadSlot{
        fn select(&mut self,_:&[Option<Task>])->Option<TaskId>{None}
        fn select_slot(&mut self,_:&[Option<Task>])->Result<Option<usize>,Error>{Ok(Some(usize::MAX))}
    }
    #[test]fn invalid_slot_policy_and_empty_scheduler(){
        let mut s=Scheduler::<_,1>::new(BadSlot);s.spawn(TaskId(1)).unwrap();
        assert_eq!(s.dispatch(),Err(Error::InvalidSelection));
        assert_eq!(s.current(),None);
        assert_eq!(s.tasks()[0].unwrap().state,State::Runnable);
        let mut empty=Scheduler::<_,0>::new(RoundRobin::default());
        assert_eq!(empty.dispatch(),Ok(None));
    }
    struct Bad;
    impl Policy for Bad{fn select(&mut self,_:&[Option<Task>])->Option<TaskId>{Some(TaskId(999))}}
    #[test]fn invalid_policy_cannot_corrupt_state(){
        let mut s=Scheduler::<_,1>::new(Bad);s.spawn(TaskId(1)).unwrap();
        assert_eq!(s.dispatch(),Err(Error::InvalidSelection));assert_eq!(s.current(),None);
        assert_eq!(s.tasks()[0].unwrap().state,State::Runnable);
    }
}
