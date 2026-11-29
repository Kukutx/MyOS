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
}
#[derive(Default)]
pub struct RoundRobin{cursor:usize}
impl Policy for RoundRobin{
    fn select(&mut self,tasks:&[Option<Task>])->Option<TaskId>{
        if tasks.is_empty(){return None;}
        self.cursor%=tasks.len();
        for _ in 0..tasks.len(){
            let i=self.cursor;self.cursor=(i+1)%tasks.len();
            if let Some(t)=tasks[i]{if t.state==State::Runnable{return Some(t.id);}}
        }
        None
    }
}
pub struct Scheduler<P,const N:usize>{tasks:[Option<Task>;N],policy:P,current:Option<TaskId>}
impl<P:Policy,const N:usize> Scheduler<P,N>{
    pub fn new(policy:P)->Self{Self{tasks:[None;N],policy,current:None}}
    fn index(&self,id:TaskId)->Result<usize,Error>{self.tasks.iter().position(|t|t.is_some_and(|t|t.id==id)).ok_or(Error::Unknown)}
    pub fn tasks(&self)->&[Option<Task>]{&self.tasks}
    pub fn current(&self)->Option<TaskId>{self.current}
    pub fn spawn(&mut self,id:TaskId)->Result<(),Error>{
        if self.index(id).is_ok(){return Err(Error::Duplicate);}
        let slot=self.tasks.iter_mut().find(|t|t.is_none()).ok_or(Error::Full)?;
        *slot=Some(Task{id,state:State::Runnable});Ok(())
    }
    pub fn dispatch(&mut self)->Result<Option<TaskId>,Error>{
        if self.current.is_some(){return Err(Error::AlreadyRunning);}
        let Some(id)=self.policy.select(&self.tasks)else{return Ok(None);};
        let i=self.index(id).map_err(|_|Error::InvalidSelection)?;
        let t=self.tasks[i].as_mut().ok_or(Error::InvalidSelection)?;
        if t.state!=State::Runnable{return Err(Error::InvalidSelection);}
        t.state=State::Running;self.current=Some(id);Ok(Some(id))
    }
    fn stop_current(&mut self,next:State)->Result<TaskId,Error>{
        let id=self.current.ok_or(Error::InvalidTransition)?;
        let i=self.index(id)?;let t=self.tasks[i].as_mut().ok_or(Error::Unknown)?;
        if t.state!=State::Running{return Err(Error::InvalidTransition);}
        t.state=next;self.current=None;Ok(id)
    }
    pub fn yield_current(&mut self)->Result<TaskId,Error>{self.stop_current(State::Runnable)}
    pub fn block_current(&mut self)->Result<TaskId,Error>{self.stop_current(State::Blocked)}
    pub fn exit_current(&mut self)->Result<TaskId,Error>{self.stop_current(State::Exited)}
    pub fn wake(&mut self,id:TaskId)->Result<(),Error>{
        let i=self.index(id)?;let t=self.tasks[i].as_mut().ok_or(Error::Unknown)?;
        if t.state!=State::Blocked{return Err(Error::InvalidTransition);}
        t.state=State::Runnable;Ok(())
    }
    pub fn reap(&mut self,id:TaskId)->Result<(),Error>{
        let i=self.index(id)?;
        if !self.tasks[i].is_some_and(|t|t.state==State::Exited){return Err(Error::InvalidTransition);}
        self.tasks[i]=None;Ok(())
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
    struct Bad;
    impl Policy for Bad{fn select(&mut self,_:&[Option<Task>])->Option<TaskId>{Some(TaskId(999))}}
    #[test]fn invalid_policy_cannot_corrupt_state(){
        let mut s=Scheduler::<_,1>::new(Bad);s.spawn(TaskId(1)).unwrap();
        assert_eq!(s.dispatch(),Err(Error::InvalidSelection));assert_eq!(s.current(),None);
        assert_eq!(s.tasks()[0].unwrap().state,State::Runnable);
    }
}
