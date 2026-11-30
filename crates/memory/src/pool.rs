//! Physical frame ownership tracking. The caller supplies exclusive usable ranges.
use heimdall_identity::{Domain,Issuer};
use crate::{Frame, regions::{Regions, Error as RegionError}};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error { Exhausted, TrackingFull, GenerationExhausted, IdentityExhausted, InvalidAllocation, Region(RegionError) }
#[derive(Debug)]
pub struct Allocation { frame: Frame, generation: u64, domain:Domain, slot:usize }
impl Allocation { pub fn frame(&self) -> Frame { self.frame } }
#[derive(Debug, Clone, Copy)]
enum Record {
    // Released frames remain in the tracking table so returning a page
    // never needs another free-region descriptor.
    Free(Option<Frame>),
    Live { frame: Frame, generation: u64 },
}

/// Fixed-capacity pool, with explicit release. Tokens are local to the pool
/// that issued them; foreign tokens are rejected. Physical ranges must remain exclusive.
pub struct FramePool<const R: usize, const A: usize> {
    free: Regions<R>,
    records: [Record; A],
    next_free:[Option<usize>;A],
    head:Option<usize>,
    generation: u64,
    issuer:Issuer,
    outstanding: usize,
    recycled: u64,
}
impl<const R:usize,const A:usize> FramePool<R,A> {
    pub fn new(free:Regions<R>) -> Self { Self { free, records:[Record::Free(None);A],next_free:core::array::from_fn(|i|(i+1<A).then_some(i+1)),head:(A>0).then_some(0),generation:0,issuer:Issuer::new(),outstanding:0,recycled:0 } }
    pub fn allocate(&mut self) -> Result<Allocation,Error> {
        let slot=self.head.ok_or(Error::TrackingFull)?;
        let generation=self.generation.checked_add(1).ok_or(Error::GenerationExhausted)?;
        // A failed empty-pool request must not acquire an identity.
        if matches!(self.records[slot],Record::Free(None))&&self.free.remaining_frames()==0{
            return Err(Error::Exhausted);
        }
        let domain=self.issuer.issue().map_err(|_|Error::IdentityExhausted)?;
        let frame=match self.records[slot]{
            Record::Free(Some(frame))=>{self.recycled-=1;frame},
            Record::Free(None)=>self.free.allocate().ok_or(Error::Exhausted)?,
            Record::Live{..}=>return Err(Error::InvalidAllocation),
        };
        self.head=self.next_free[slot].take();
        self.records[slot]=Record::Live{frame,generation};
        self.generation=generation; self.outstanding+=1;
        Ok(Allocation{frame,generation,domain,slot})
    }
    /// Number of additional frames that can be tracked, independent of
    /// the amount of untouched physical memory.
    pub fn tracking_available(&self)->usize{A-self.outstanding}
    /// Preflight a group request before acquiring any frame or generation.
    /// No allocations or ownership changes on normal capacity failures.
    pub fn check_capacity(&self,count:usize)->Result<(),Error>{
        if count>self.tracking_available(){return Err(Error::TrackingFull);}
        let count=u64::try_from(count).map_err(|_|Error::GenerationExhausted)?;
        if count>self.available(){return Err(Error::Exhausted);}
        self.generation.checked_add(count).ok_or(Error::GenerationExhausted)?;
        Ok(())
    }
    /// Allocate a fixed-size group transactionally. Zero-sized requests
    /// succeed without acquiring an identity. No heap is required.
    pub fn allocate_batch<const N:usize>(&mut self)->Result<[Allocation;N],Error>{
        self.check_capacity(N)?;
        let mut slots:[Option<Allocation>;N]=[const{None};N];
        for i in 0..N{
            match self.allocate(){
                Ok(a)=>slots[i]=Some(a),
                Err(e)=>{
                    // A normal capacity error was already preflighted;
                    // retain defensive rollback for unexpected errors.
                    for a in slots.iter().rev().flatten(){self.release(a)?;}
                    return Err(e);
                }
            }
        }
        Ok(slots.map(|a|a.expect("all batch allocations succeeded")))
    }
    /// Check a live allocation without changing ownership.
    pub fn owns(&self,allocation:&Allocation)->bool{
        self.issuer.current()==Some(allocation.domain)&&
            matches!(self.records.get(allocation.slot),Some(Record::Live{frame,generation}) if *frame==allocation.frame&&*generation==allocation.generation)
    }
    /// A valid token can always be released, independent of region capacity.
    /// The next allocation reuses a released frame before untouched ranges.
    pub fn release(&mut self, allocation:&Allocation) -> Result<(),Error> {
        if !self.owns(allocation){return Err(Error::InvalidAllocation);}
        self.release_owned(allocation);
        Ok(())
    }
    fn release_owned(&mut self,allocation:&Allocation){
        let slot=allocation.slot;
        self.records[slot]=Record::Free(Some(allocation.frame));
        self.next_free[slot]=self.head;self.head=Some(slot);self.outstanding-=1;self.recycled+=1;
    }
    /// Release a group atomically with respect to validation errors.
    /// Preflight every token and reject duplicates before modifying records.
    /// Linear in the number of tokens; no heap, scratch allocation,
    /// callbacks or fallible operations after admission.
    pub fn release_batch(&mut self,allocations:&[&Allocation])->Result<(),Error>{
        if allocations.len()>self.outstanding{return Err(Error::InvalidAllocation);}
        // Live slots have no free-list successor. First validate all
        // tokens, then temporarily use those unused links as seen bits.
        // On duplicate detection restore precisely the marked prefix;
        // the free-list head, records and accounting remain unchanged.
        if allocations.iter().any(|a|!self.owns(a)){return Err(Error::InvalidAllocation);}
        for (i,&allocation) in allocations.iter().enumerate(){
            let slot=allocation.slot;
            if self.next_free[slot].is_some(){
                for a in &allocations[..i]{self.next_free[a.slot]=None;}
                return Err(Error::InvalidAllocation);
            }
            self.next_free[slot]=Some(slot);
        }
        // release_owned overwrites each temporary marker with the actual
        // successor. No fallible step or callback occurs after admission.
        for &allocation in allocations{self.release_owned(allocation);}
        Ok(())
    }
    pub fn available(&self)->u64 { self.free.remaining_frames()+self.recycled }
    pub fn outstanding(&self)->usize { self.outstanding }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_reuse_and_stale_token() {
        let mut r=Regions::<4>::new(); r.add_usable(0x1000,0x4000).unwrap();
        let mut p=FramePool::<4,2>::new(r);
        let a=p.allocate().unwrap(); let b=p.allocate().unwrap();
        assert_eq!(p.outstanding(),2); assert!(matches!(p.allocate(),Err(Error::TrackingFull)));
        p.release(&a).unwrap(); assert_eq!(p.release(&a),Err(Error::InvalidAllocation));
        let c=p.allocate().unwrap(); assert_eq!(c.frame(),a.frame());
        assert_eq!(p.release(&a),Err(Error::InvalidAllocation));
        p.release(&b).unwrap(); p.release(&c).unwrap();
        assert_eq!(p.available(),3); assert_eq!(p.outstanding(),0);
    }
    #[test]
    fn exhaustion_keeps_accounting() {
        let mut r=Regions::<1>::new();r.add_usable(0x1000,0x2000).unwrap();
        let mut p=FramePool::<1,2>::new(r); let a=p.allocate().unwrap();
        assert!(matches!(p.allocate(),Err(Error::Exhausted)));
        assert_eq!(p.outstanding(),1);p.release(&a).unwrap();assert_eq!(p.available(),1);
    }
}

#[cfg(test)]
mod domain_tests{
    use super::*;
    #[test]fn rejects_foreign_and_retired_pool_tokens(){
        let mut r=Regions::<2>::new();r.add_usable(0x1000,0x2000).unwrap();
        let mut a=FramePool::<2,1>::new(r.clone());let mut b=FramePool::<2,1>::new(r.clone());
        let x=a.allocate().unwrap();let y=b.allocate().unwrap();
        assert_eq!(x.frame(),y.frame());assert!(a.owns(&x));assert!(!b.owns(&x));assert_eq!(b.release(&x),Err(Error::InvalidAllocation));assert_eq!(b.outstanding(),1);
        a.release(&x).unwrap();assert!(!a.owns(&x));b.release(&y).unwrap();
        let mut c=FramePool::<2,1>::new(r);let z=c.allocate().unwrap();
        assert_eq!(c.release(&x),Err(Error::InvalidAllocation));c.release(&z).unwrap();
    }
}

#[cfg(test)]
mod freelist_tests{
    use super::*;
    #[test]fn batch_capacity_failures_leave_frames_and_generations_unchanged(){
        let mut r=Regions::<1>::new();r.add_usable(0x1000,0x5000).unwrap();
        let mut p=FramePool::<1,3>::new(r);
        assert!(p.allocate_batch::<0>().is_ok());assert_eq!(p.generation,0);
        assert!(matches!(p.allocate_batch::<4>(),Err(Error::TrackingFull)));
        assert_eq!((p.available(),p.tracking_available(),p.generation),(4,3,0));
        let [a,b]=p.allocate_batch::<2>().unwrap();
        assert_eq!((p.available(),p.tracking_available(),p.generation),(2,1,2));
        p.release(&a).unwrap();
        let [c,d]=p.allocate_batch::<2>().unwrap();
        assert_eq!(c.frame(),a.frame());assert_ne!(d.frame(),b.frame());assert!(!p.owns(&a));
        for allocation in [&b,&c,&d]{p.release(allocation).unwrap();}
        assert_eq!((p.available(),p.tracking_available()),(4,3));
        p.generation=u64::MAX-1;
        assert!(matches!(p.allocate_batch::<2>(),Err(Error::GenerationExhausted)));
        assert_eq!((p.available(),p.tracking_available(),p.generation),(4,3,u64::MAX-1));
        let mut r=Regions::<1>::new();r.add_usable(0x1000,0x2000).unwrap();
        let mut p=FramePool::<1,4>::new(r);
        assert!(matches!(p.allocate_batch::<2>(),Err(Error::Exhausted)));
        assert_eq!((p.available(),p.tracking_available(),p.generation),(1,4,0));
    }
    #[test]fn batch_release_rejects_late_invalid_and_duplicate_tokens_without_mutation(){
        let mut r=Regions::<1>::new();r.add_usable(0x1000,0x5000).unwrap();
        let mut p=FramePool::<1,3>::new(r);
        let [a,b,c]=p.allocate_batch::<3>().unwrap();
        p.release(&b).unwrap();
        let d=p.allocate().unwrap();
        let before=(p.available(),p.outstanding(),p.head,p.generation,p.recycled);
        assert!(p.release_batch(&[]).is_ok());
        assert_eq!(p.release_batch(&[&a,&b]),Err(Error::InvalidAllocation));
        assert_eq!(p.release_batch(&[&a,&a]),Err(Error::InvalidAllocation));
        let mut other=Regions::<1>::new();other.add_usable(0x8000,0x9000).unwrap();
        let mut q=FramePool::<1,1>::new(other);
        let foreign=q.allocate().unwrap();
        assert_eq!(p.release_batch(&[&c,&foreign]),Err(Error::InvalidAllocation));
        assert_eq!((p.available(),p.outstanding(),p.head,p.generation,p.recycled),before);
        for token in [&a,&c,&d]{assert!(p.owns(token));}
        p.release_batch(&[&a,&c,&d]).unwrap();
        assert_eq!((p.available(),p.outstanding()),(4,0));
        assert!(p.release_batch(&[&d]).is_err());
        let next=p.allocate().unwrap();assert_eq!(next.frame(),d.frame());assert!(!p.owns(&d));
        p.release(&next).unwrap();q.release(&foreign).unwrap();
    }
    #[test]fn large_batch_duplicate_rolls_back_all_temporary_links(){
        let mut r=Regions::<1>::new();r.add_usable(0x1000,0x101000).unwrap();
        let mut p=FramePool::<1,256>::new(r);
        let tokens=p.allocate_batch::<256>().unwrap();
        let mut refs=tokens.each_ref();
        refs[255]=&tokens[0];
        let before=p.next_free;
        assert_eq!(p.release_batch(&refs),Err(Error::InvalidAllocation));
        assert_eq!(p.next_free,before);
        assert_eq!((p.available(),p.outstanding()),(0,256));
        assert!(tokens.iter().all(|a|p.owns(a)));
        p.release_batch(&tokens.each_ref()).unwrap();
        assert_eq!((p.available(),p.outstanding()),(256,0));
        let next=p.allocate_batch::<256>().unwrap();
        for (old,new) in tokens.iter().rev().zip(&next){
            assert_eq!(old.frame(),new.frame());assert!(!p.owns(old));
        }
        p.release_batch(&next.each_ref()).unwrap();
    }
    #[test]fn exhausted_empty_pool_does_not_acquire_domain(){
        let mut p=FramePool::<1,2>::new(Regions::new());
        assert_eq!(p.issuer.current(),None);
        assert!(matches!(p.allocate(),Err(Error::Exhausted)));
        assert_eq!(p.issuer.current(),None);
        assert_eq!((p.outstanding(),p.generation,p.available()),(0,0,0));
    }
    #[test]fn zero_slots_and_fragmented_release_preserve_tracking(){
        let mut r=Regions::<1>::new();r.add_usable(0x1000,0x5000).unwrap();
        let mut empty=FramePool::<1,0>::new(r.clone());assert!(matches!(empty.allocate(),Err(Error::TrackingFull)));
        let mut p=FramePool::<1,3>::new(r);let a=p.allocate().unwrap();let b=p.allocate().unwrap();let c=p.allocate().unwrap();
        assert!(matches!(p.allocate(),Err(Error::TrackingFull)));
        assert_eq!(p.release(&a),Ok(()));
        assert_eq!(p.outstanding(),2);assert_eq!(p.available(),2);
        let fresh=p.allocate().unwrap();assert_eq!(fresh.frame(),a.frame());
        assert_eq!(p.release(&a),Err(Error::InvalidAllocation));
        p.release(&c).unwrap();p.release(&b).unwrap();p.release(&fresh).unwrap();
        assert_eq!(p.available(),4);assert_eq!(p.outstanding(),0);
        let x=p.allocate().unwrap();let y=p.allocate().unwrap();let z=p.allocate().unwrap();
        assert_ne!(x.frame(),y.frame());assert_ne!(x.frame(),z.frame());assert_ne!(y.frame(),z.frame());
        p.release(&x).unwrap();p.release(&y).unwrap();p.release(&z).unwrap();
        assert_eq!(p.available(),4);
    }
}
