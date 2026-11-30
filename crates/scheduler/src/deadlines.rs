//! Indexed bounded min-heap for task deadlines. Each task slot has at most
//! one outstanding deadline; cancellation and expiration cost O(log N).
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum DeadlineError{InvalidSlot,AlreadyScheduled}
pub struct Deadlines<const N:usize>{
    heap:[usize;N],positions:[Option<usize>;N],at:[u64;N],len:usize,
}
impl<const N:usize> Default for Deadlines<N>{fn default()->Self{Self::new()}}
impl<const N:usize> Deadlines<N>{
    pub fn new()->Self{Self{heap:[0;N],positions:[None;N],at:[0;N],len:0}}
    fn key(&self,i:usize)->(u64,usize){let slot=self.heap[i];(self.at[slot],slot)}
    fn swap(&mut self,a:usize,b:usize){
        self.heap.swap(a,b);
        self.positions[self.heap[a]]=Some(a);self.positions[self.heap[b]]=Some(b);
    }
    fn up(&mut self,mut i:usize){
        while i>0{
            let parent=(i-1)/2;
            if self.key(parent)<=self.key(i){break;}
            self.swap(parent,i);i=parent;
        }
    }
    fn down(&mut self,mut i:usize){
        loop{
            if i>=self.len/2{break;}
            let left=2*i+1;let right=left+1;
            let child=if right<self.len&&self.key(right)<self.key(left){right}else{left};
            if self.key(i)<=self.key(child){break;}
            self.swap(i,child);i=child;
        }
    }
    pub(crate) fn insert(&mut self,slot:usize,at:u64){
        self.try_insert(slot,at).expect("internal task owns an unscheduled slot");
    }
    /// Validate external slot indices and prevent replacing a live deadline.
    pub fn try_insert(&mut self,slot:usize,at:u64)->Result<(),DeadlineError>{
        let position=self.positions.get(slot).ok_or(DeadlineError::InvalidSlot)?;
        if position.is_some(){return Err(DeadlineError::AlreadyScheduled);}
        let i=self.len;self.len+=1;self.heap[i]=slot;
        self.at[slot]=at;self.positions[slot]=Some(i);self.up(i);Ok(())
    }
    pub fn cancel(&mut self,slot:usize)->bool{
        let Some(i)=self.positions.get_mut(slot).and_then(Option::take)else{return false;};
        self.len-=1;
        if i!=self.len{
            let moved=self.heap[self.len];self.heap[i]=moved;self.positions[moved]=Some(i);
            if i>0&&self.key(i)<self.key((i-1)/2){self.up(i);}else{self.down(i);}
        }
        true
    }
    pub fn next(&self)->Option<u64>{if self.len==0{None}else{Some(self.at[self.heap[0]])}}
    pub fn pop_due(&mut self,now:u64)->Option<usize>{
        if self.next().is_none_or(|at|at>now){return None;}
        let slot=self.heap[0];self.cancel(slot);Some(slot)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn public_queue_rejects_bad_slots_without_mutation(){
        let mut h=Deadlines::<2>::new();
        assert_eq!(h.try_insert(2,1),Err(DeadlineError::InvalidSlot));
        assert!(!h.cancel(usize::MAX));
        h.try_insert(0,10).unwrap();
        assert_eq!(h.try_insert(0,1),Err(DeadlineError::AlreadyScheduled));
        assert_eq!(h.next(),Some(10));
        assert!(h.cancel(0));assert_eq!(h.next(),None);
        h.try_insert(0,1).unwrap();assert_eq!(h.pop_due(1),Some(0));
        assert_eq!(Deadlines::<0>::new().try_insert(0,1),Err(DeadlineError::InvalidSlot));
    }
    #[test]fn indexed_heap_matches_ordered_reference(){
        let mut h=Deadlines::<64>::new();let mut model=[None;64];let mut seed=12u32;
        for _ in 0..8192{
            seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let slot=((seed>>8)&63) as usize;let now=u64::from(seed>>16);
            match seed&3{
                0|1 if model[slot].is_none()=>{h.insert(slot,now);model[slot]=Some(now);}
                2=>{assert_eq!(h.cancel(slot),model[slot].take().is_some());}
                3=>{
                    let expected=model.iter().enumerate().filter_map(|(i,a)|a.filter(|v|*v<=now).map(|v|(v,i))).min().map(|(_,i)|i);
                    assert_eq!(h.pop_due(now),expected);if let Some(i)=expected{model[i]=None;}
                }
                _=>{}
            }
            assert_eq!(h.next(),model.iter().flatten().copied().min());
        }
        let mut last=None;
        while let Some(i)=h.pop_due(u64::MAX){
            let key=(model[i].take().unwrap(),i);
            assert!(last.is_none_or(|old|old<=key));last=Some(key);
        }
        assert!(model.iter().all(Option::is_none));
        assert_eq!(Deadlines::<0>::new().next(),None);
    }
}
