//! Physical frame ownership tracking. The caller supplies exclusive usable ranges.
use heimdallos_identity::{Domain,Issuer};
use crate::{Frame, PAGE_SIZE, regions::{Regions, Error as RegionError}};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error { Exhausted, TrackingFull, GenerationExhausted, IdentityExhausted, InvalidAllocation, Region(RegionError) }
#[derive(Debug)]
pub struct Allocation { frame: Frame, generation: u64, domain:Domain, slot:usize }
impl Allocation { pub fn frame(&self) -> Frame { self.frame } }
#[derive(Debug, Clone, Copy)]
struct Record { frame: Frame, generation: u64 }

/// Fixed-capacity pool, with explicit release. Tokens are local to the pool
/// that issued them; foreign tokens are rejected. Physical ranges must remain exclusive.
pub struct FramePool<const R: usize, const A: usize> {
    free: Regions<R>,
    records: [Option<Record>; A],
    next_free:[Option<usize>;A],
    head:Option<usize>,
    generation: u64,
    issuer:Issuer,
    outstanding: usize,
}
impl<const R:usize,const A:usize> FramePool<R,A> {
    pub fn new(free:Regions<R>) -> Self { Self { free, records:[None;A],next_free:core::array::from_fn(|i|(i+1<A).then_some(i+1)),head:(A>0).then_some(0),generation:0,issuer:Issuer::new(),outstanding:0 } }
    pub fn allocate(&mut self) -> Result<Allocation,Error> {
        let slot=self.head.ok_or(Error::TrackingFull)?;
        let generation=self.generation.checked_add(1).ok_or(Error::GenerationExhausted)?;
        let domain=self.issuer.issue().map_err(|_|Error::IdentityExhausted)?;
        let frame=self.free.allocate().ok_or(Error::Exhausted)?;
        self.head=self.next_free[slot].take();
        self.records[slot]=Some(Record{frame,generation});
        self.generation=generation; self.outstanding+=1;
        Ok(Allocation{frame,generation,domain,slot})
    }
    /// On failure the allocation remains live; the caller can retry.
    pub fn release(&mut self, allocation:&Allocation) -> Result<(),Error> {
        if self.issuer.current()!=Some(allocation.domain){return Err(Error::InvalidAllocation);}
        let slot=allocation.slot;
        if !self.records.get(slot).copied().flatten().is_some_and(|r|r.frame==allocation.frame&&r.generation==allocation.generation){return Err(Error::InvalidAllocation);}
        let start=allocation.frame.0;
        self.free.add_usable(start,start.checked_add(PAGE_SIZE).ok_or(Error::InvalidAllocation)?).map_err(Error::Region)?;
        self.records[slot]=None;
        self.next_free[slot]=self.head;self.head=Some(slot);self.outstanding-=1;
        Ok(())
    }
    pub fn available(&self)->u64 { self.free.remaining_frames() }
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
        assert_eq!(x.frame(),y.frame());assert_eq!(b.release(&x),Err(Error::InvalidAllocation));assert_eq!(b.outstanding(),1);
        a.release(&x).unwrap();b.release(&y).unwrap();
        let mut c=FramePool::<2,1>::new(r);let z=c.allocate().unwrap();
        assert_eq!(c.release(&x),Err(Error::InvalidAllocation));c.release(&z).unwrap();
    }
}

#[cfg(test)]
mod freelist_tests{
    use super::*;
    #[test]fn zero_slots_and_failed_release_preserve_tracking(){
        let mut r=Regions::<1>::new();r.add_usable(0x1000,0x5000).unwrap();
        let mut empty=FramePool::<1,0>::new(r.clone());assert!(matches!(empty.allocate(),Err(Error::TrackingFull)));
        let mut p=FramePool::<1,3>::new(r);let a=p.allocate().unwrap();let b=p.allocate().unwrap();let c=p.allocate().unwrap();
        assert_eq!(p.release(&a),Err(Error::Region(RegionError::Capacity)));
        assert_eq!(p.outstanding(),3);assert!(matches!(p.allocate(),Err(Error::TrackingFull)));
        p.release(&c).unwrap();p.release(&b).unwrap();p.release(&a).unwrap();
        assert_eq!(p.available(),4);assert_eq!(p.outstanding(),0);
        let fresh=p.allocate().unwrap();assert_eq!(p.release(&a),Err(Error::InvalidAllocation));p.release(&fresh).unwrap();
    }
}
