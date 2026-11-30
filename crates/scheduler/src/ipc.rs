//! Bounded FIFO task mailboxes; external synchronization is required across CPUs.
use crate::TaskId;
use heimdall_identity::{Domain,Issuer};
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Endpoint{index:usize,generation:u64,domain:Domain}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Full,Empty,Duplicate,Stale,GenerationExhausted,IdentityExhausted,PendingMessages}
#[derive(Debug,PartialEq,Eq)]
pub struct SendError<T>{pub reason:Error,pub payload:T}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Message<T>{pub sender:TaskId,pub payload:T}
pub(crate) struct Mailbox<T,const Q:usize>{owner:TaskId,generation:u64,queue:[Option<Message<T>>;Q],head:usize,len:usize}
pub struct Mailboxes<T,const N:usize,const Q:usize>{boxes:[Option<Mailbox<T,Q>>;N],generation:u64,issuer:Issuer}
impl<T,const N:usize,const Q:usize> Default for Mailboxes<T,N,Q>{fn default()->Self{Self::new()}}
impl<T,const N:usize,const Q:usize> Mailboxes<T,N,Q>{
    pub const fn new()->Self{Self{boxes:[const{None};N],generation:0,issuer:Issuer::new()}}
    pub fn open(&mut self,owner:TaskId)->Result<Endpoint,Error>{
        if self.boxes.iter().flatten().any(|b|b.owner==owner){return Err(Error::Duplicate);}
        let index=self.boxes.iter().position(Option::is_none).ok_or(Error::Full)?;let generation=self.generation.checked_add(1).ok_or(Error::GenerationExhausted)?;
        let domain=self.issuer.issue().map_err(|_|Error::IdentityExhausted)?;
        self.boxes[index]=Some(Mailbox{owner,generation,queue:[const{None};Q],head:0,len:0});self.generation=generation;Ok(Endpoint{index,generation,domain})
    }
    fn get(&mut self,id:Endpoint)->Result<&mut Mailbox<T,Q>,Error>{if self.issuer.current()!=Some(id.domain){return Err(Error::Stale);}self.boxes.get_mut(id.index).and_then(Option::as_mut).filter(|b|b.generation==id.generation).ok_or(Error::Stale)}
    /// Transfer ownership only on success. A rejected send returns the original payload.
    pub fn send(&mut self,from:Endpoint,to:Endpoint,payload:T)->Result<(),SendError<T>>{
        let sender=match self.get(from){Ok(b)=>b.owner,Err(reason)=>return Err(SendError{reason,payload})};
        let b=match self.get(to){Ok(b)=>b,Err(reason)=>return Err(SendError{reason,payload})};
        if b.len==Q{return Err(SendError{reason:Error::Full,payload});}
        let tail=(b.head+b.len)%Q;b.queue[tail]=Some(Message{sender,payload});b.len+=1;Ok(())
    }
    pub fn receive(&mut self,id:Endpoint)->Result<Message<T>,Error>{let b=self.get(id)?;if b.len==0{return Err(Error::Empty);}let m=b.queue[b.head].take().ok_or(Error::Empty)?;b.head=(b.head+1)%Q;b.len-=1;Ok(m)}
    /// Closing a nonempty mailbox requires explicit draining or discard.
    pub fn close(&mut self,id:Endpoint)->Result<(),Error>{let (_,mailbox)=self.detach(id,false)?;drop(mailbox);Ok(())}
    pub fn discard(&mut self,id:Endpoint)->Result<usize,Error>{let (dropped,mailbox)=self.detach(id,true)?;drop(mailbox);Ok(dropped)}
    // Remove ownership before running any user-defined payload destructor.
    // TaskSystem can commit its corresponding lifecycle transition first.
    pub(crate) fn detach(&mut self,id:Endpoint,discard:bool)->Result<(usize,Mailbox<T,Q>),Error>{
        let len=self.get(id)?.len;
        if !discard&&len!=0{return Err(Error::PendingMessages);}
        let mailbox=self.boxes[id.index].take().ok_or(Error::Stale)?;
        Ok((len,mailbox))
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn fifo_backpressure_and_stale(){
        let mut m=Mailboxes::<u32,2,2>::new();let a=m.open(TaskId(1)).unwrap();let b=m.open(TaskId(2)).unwrap();m.send(a,b,10).unwrap();m.send(a,b,20).unwrap();assert_eq!(m.send(a,b,30),Err(SendError{reason:Error::Full,payload:30}));
        assert_eq!(m.receive(b),Ok(Message{sender:TaskId(1),payload:10}));m.send(a,b,30).unwrap();assert_eq!(m.receive(b).unwrap().payload,20);assert_eq!(m.receive(b).unwrap().payload,30);assert_eq!(m.receive(b),Err(Error::Empty));m.close(b).unwrap();let c=m.open(TaskId(3)).unwrap();assert_eq!(m.send(a,b,1),Err(SendError{reason:Error::Stale,payload:1}));m.send(a,c,2).unwrap();assert_eq!(m.receive(c).unwrap().payload,2);
    }
    #[test]fn zero_capacity(){let mut m=Mailboxes::<u32,1,0>::new();let a=m.open(TaskId(1)).unwrap();assert_eq!(m.send(a,a,0),Err(SendError{reason:Error::Full,payload:0}));assert_eq!(m.receive(a),Err(Error::Empty));}
}

#[cfg(test)]
mod domain_tests{
    use super::*;
    #[test]fn foreign_endpoints_cannot_send_receive_or_close(){
        let mut a=Mailboxes::<u32,1,1>::new();let mut b=Mailboxes::<u32,1,1>::new();
        let x=a.open(TaskId(1)).unwrap();let y=b.open(TaskId(1)).unwrap();
        assert_eq!(b.send(x,y,7),Err(SendError{reason:Error::Stale,payload:7}));
        assert_eq!(b.send(y,x,7),Err(SendError{reason:Error::Stale,payload:7}));
        assert_eq!(b.receive(x),Err(Error::Stale));assert_eq!(b.close(x),Err(Error::Stale));
        assert_eq!(b.receive(y),Err(Error::Empty));b.send(y,y,9).unwrap();assert_eq!(b.receive(y).unwrap().payload,9);
    }
}

#[cfg(test)]
mod ownership_tests{
    use super::*;
    #[test]fn rejected_send_preserves_noncopy_payload_and_close_is_explicit(){
        #[derive(Debug,PartialEq,Eq)]
        struct Owned([u8;4]);
        let mut m=Mailboxes::<Owned,1,1>::new();let endpoint=m.open(TaskId(1)).unwrap();
        m.send(endpoint,endpoint,Owned(*b"one!")).unwrap();
        let failure=m.send(endpoint,endpoint,Owned(*b"two!")).unwrap_err();
        assert_eq!(failure.reason,Error::Full);assert_eq!(m.close(endpoint),Err(Error::PendingMessages));
        assert_eq!(m.receive(endpoint).unwrap().payload,Owned(*b"one!"));
        m.send(endpoint,endpoint,failure.payload).unwrap();
        assert_eq!(m.receive(endpoint).unwrap().payload,Owned(*b"two!"));
        m.send(endpoint,endpoint,Owned(*b"bye!")).unwrap();assert_eq!(m.discard(endpoint),Ok(1));
        assert_eq!(m.receive(endpoint),Err(Error::Stale));
    }
}
