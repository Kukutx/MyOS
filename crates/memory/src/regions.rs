//! Fixed-capacity disjoint physical ranges. Changes are transactional on failure.
use crate::{Frame, PAGE_SIZE};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range { pub start: u64, pub end: u64 }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error { Invalid, Capacity, Overflow }
#[derive(Debug, Clone)]
pub struct Regions<const N: usize> { ranges: [Range; N], len: usize, frames:u64 }
impl<const N: usize> Default for Regions<N> { fn default() -> Self { Self::new() } }
impl<const N: usize> Regions<N> {
    pub const fn new() -> Self { Self { ranges: [Range { start: 0, end: 0 }; N], len: 0, frames:0 } }
    pub fn ranges(&self) -> &[Range] { &self.ranges[..self.len] }
    fn pages(range:Range)->u64{(range.end-range.start)/PAGE_SIZE}
    // Replace a contiguous run of descriptors after checking capacity.
    // The operation cannot fail after the first write.
    fn replace(&mut self,first:usize,last:usize,replacement:&[Range])->Result<(),Error>{
        let len=self.len-(last-first)+replacement.len();
        if len>N{return Err(Error::Capacity);}
        let removed=self.ranges[first..last].iter().copied().map(Self::pages).sum::<u64>();
        let added=replacement.iter().copied().map(Self::pages).sum::<u64>();
        let tail=first+replacement.len();
        self.ranges.copy_within(last..self.len,tail);
        self.ranges[first..tail].copy_from_slice(replacement);
        self.len=len;
        self.frames=self.frames-removed+added;
        Ok(())
    }
    pub fn add_usable(&mut self, start:u64,end:u64)->Result<(),Error>{
        if start>end{return Err(Error::Invalid);}
        if start==end{return Ok(());}
        let end=end&!(PAGE_SIZE-1);
        // No representable complete page can lie in the final partial
        // interval of a u64 address space. Rejecting that interval as
        // overflow would incorrectly reject an otherwise valid empty add.
        if start>=end{return Ok(());}
        let start=start.checked_add(PAGE_SIZE-1).ok_or(Error::Overflow)?&!(PAGE_SIZE-1);
        if start>=end{return Ok(());}
        let first=self.ranges().partition_point(|r|r.end<start);
        let mut last=first;
        let mut merged=Range{start,end};
        while last<self.len&&self.ranges[last].start<=merged.end{
            let range=self.ranges[last];
            merged.start=merged.start.min(range.start);
            merged.end=merged.end.max(range.end);
            last+=1;
        }
        self.replace(first,last,&[merged])
    }
    pub fn reserve(&mut self,start:u64,end:u64)->Result<(),Error>{
        if start>end{return Err(Error::Invalid);}
        if start==end{return Ok(());}
        let start=start&!(PAGE_SIZE-1);
        // Our exclusive aligned range ends are representable u64 values.
        // Round outward only as far as the largest representable end:
        // no tracked complete frame can extend above that boundary.
        let end=end.saturating_add(PAGE_SIZE-1)&!(PAGE_SIZE-1);
        let first=self.ranges().partition_point(|r|r.end<=start);
        let last=self.ranges().partition_point(|r|r.start<end);
        if first>=last{return Ok(());}
        let mut fragments=[Range{start:0,end:0};2];
        let mut count=0;
        let left=self.ranges[first];let right=self.ranges[last-1];
        if left.start<start{fragments[count]=Range{start:left.start,end:start};count+=1;}
        if right.end>end{fragments[count]=Range{start:end,end:right.end};count+=1;}
        self.replace(first,last,&fragments[..count])
    }
    pub fn allocate(&mut self) -> Option<Frame> {
        if self.len == 0 { return None; }
        let frame=Frame(self.ranges[0].start);
        self.ranges[0].start+=PAGE_SIZE;
        self.frames-=1;
        if self.ranges[0].start==self.ranges[0].end {
            self.ranges.copy_within(1..self.len,0); self.len-=1;
        }
        Some(frame)
    }
    /// Reserve one aligned power-of-two extent, transactionally on error.
    pub fn take_aligned(&mut self,order:u8)->Result<Option<Frame>,Error>{
        let size=1u64.checked_shl(order.into()).and_then(|n|n.checked_mul(PAGE_SIZE)).ok_or(Error::Overflow)?;
        let mut blocked=false;
        for i in 0..self.len{
            let r=self.ranges[i];
            let Some(mut start)=r.start.checked_add(size-1).map(|n|n&!(size-1))else{continue;};
            let Some(mut end)=start.checked_add(size)else{continue;};
            if end>r.end{continue;}
            // A middle allocation splits a range. When metadata is full,
            // prefer an aligned trailing edge or another representable range.
            if self.len==N && start>r.start && end<r.end{
                if r.end&(size-1)==0{end=r.end;start=end-size;}
                else{blocked=true;continue;}
            }
            self.reserve(start,end)?;return Ok(Some(Frame(start)));
        }
        if blocked{Err(Error::Capacity)}else{Ok(None)}
    }
    pub fn remaining_frames(&self)->u64{self.frames}
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merge_reserve_allocate() {
        let mut r=Regions::<4>::new();
        r.add_usable(0x3000,0x8000).unwrap();
        r.add_usable(1,0x4000).unwrap();
        r.reserve(0x2001,0x3001).unwrap();
        assert_eq!(r.ranges(), &[Range{start:0x1000,end:0x2000},Range{start:0x4000,end:0x8000}]);
        assert_eq!(r.remaining_frames(),5);
        assert_eq!(r.allocate(),Some(Frame(0x1000)));
        assert_eq!(r.allocate(),Some(Frame(0x4000)));
    }
    #[test]
    fn aligned_allocation_uses_edges_or_other_ranges_when_full() {
        let mut edge=Regions::<1>::new();
        edge.add_usable(0x1000,0x6000).unwrap();
        assert_eq!(edge.take_aligned(1),Ok(Some(Frame(0x4000))));
        assert_eq!(edge.ranges(),&[Range{start:0x1000,end:0x4000}]);

        let mut other=Regions::<2>::new();
        other.add_usable(0x1000,0x5000).unwrap();
        other.add_usable(0x8000,0xa000).unwrap();
        assert_eq!(other.take_aligned(1),Ok(Some(Frame(0x8000))));
        assert_eq!(other.ranges(),&[Range{start:0x1000,end:0x5000}]);

        let mut blocked=Regions::<1>::new();
        blocked.add_usable(0x1000,0x5000).unwrap();
        assert_eq!(blocked.take_aligned(1),Err(Error::Capacity));
        assert_eq!(blocked.ranges(),&[Range{start:0x1000,end:0x5000}]);
        assert_eq!(blocked.take_aligned(3),Ok(None));
    }
    #[test]
    fn in_place_intervals_match_a_page_bitmap_under_fragmentation(){
        const PAGES:usize=64;
        let mut ranges=Regions::<8>::new();
        let mut model=0u64;let mut seed=0x9e3779b9u32;
        for _ in 0..8192{
            seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let start=(seed as usize>>8)%PAGES;
            let len=((seed>>24) as usize%12+1).min(PAGES-start);
            let end=start+len;
            let mask=((1u64<<len)-1)<<start;
            let before=ranges.clone();
            match seed&3{
                0|1=>{
                    let expected=model|mask;
                    match ranges.add_usable(start as u64*PAGE_SIZE,end as u64*PAGE_SIZE){
                        Ok(())=>model=expected,
                        Err(Error::Capacity)=>assert_eq!(ranges.ranges(),before.ranges()),
                        Err(e)=>panic!("unexpected {e:?}"),
                    }
                }
                2=>{
                    let expected=model&!mask;
                    match ranges.reserve(start as u64*PAGE_SIZE,end as u64*PAGE_SIZE){
                        Ok(())=>model=expected,
                        Err(Error::Capacity)=>assert_eq!(ranges.ranges(),before.ranges()),
                        Err(e)=>panic!("unexpected {e:?}"),
                    }
                }
                _=>{
                    if model==0{assert_eq!(ranges.allocate(),None);}
                    else{
                        let bit=model.trailing_zeros();
                        assert_eq!(ranges.allocate(),Some(Frame(u64::from(bit)*PAGE_SIZE)));
                        model&=!(1u64<<bit);
                    }
                }
            }
            assert_eq!(ranges.remaining_frames(),u64::from(model.count_ones()));
            let mut observed=0u64;
            for r in ranges.ranges(){
                for page in r.start/PAGE_SIZE..r.end/PAGE_SIZE{observed|=1u64<<page;}
            }
            assert_eq!(observed,model);
            assert!(ranges.ranges().windows(2).all(|pair|pair[0].end<pair[1].start));
        }
    }
    #[test]
    fn zero_capacity_and_noop_mutations(){
        let mut empty=Regions::<0>::new();
        assert_eq!(empty.add_usable(0,PAGE_SIZE),Err(Error::Capacity));
        assert_eq!(empty.reserve(0,PAGE_SIZE),Ok(()));
        assert_eq!(empty.remaining_frames(),0);
        let mut r=Regions::<1>::new();
        r.add_usable(0,4*PAGE_SIZE).unwrap();
        assert_eq!(r.add_usable(PAGE_SIZE,2*PAGE_SIZE),Ok(()));
        assert_eq!(r.reserve(8*PAGE_SIZE,9*PAGE_SIZE),Ok(()));
        assert_eq!(r.remaining_frames(),4);
        assert_eq!(r.reserve(PAGE_SIZE,2*PAGE_SIZE),Err(Error::Capacity));
        assert_eq!(r.remaining_frames(),4);
    }
    #[test]
    fn high_address_rounding_reserves_every_representable_frame(){
        let top=u64::MAX&!(PAGE_SIZE-1);
        let mut r=Regions::<2>::new();
        r.add_usable(top-3*PAGE_SIZE,u64::MAX).unwrap();
        assert_eq!(r.ranges(),&[Range{start:top-3*PAGE_SIZE,end:top}]);
        assert_eq!(r.remaining_frames(),3);
        // No complete page exists in the final partial interval.
        r.add_usable(top+1,u64::MAX).unwrap();
        r.reserve(top+1,u64::MAX).unwrap();
        assert_eq!(r.remaining_frames(),3);
        // A reservation extending into that partial interval must still
        // remove every intersecting tracked page below it.
        r.reserve(top-1,u64::MAX).unwrap();
        assert_eq!(r.ranges(),&[Range{start:top-3*PAGE_SIZE,end:top-PAGE_SIZE}]);
        assert_eq!(r.remaining_frames(),2);
        r.reserve(0,u64::MAX).unwrap();
        assert_eq!(r.remaining_frames(),0);
        assert!(r.ranges().is_empty());
        assert_eq!(r.allocate(),None);
    }
    #[test]
    fn capacity_failure_does_not_mutate() {
        let mut r=Regions::<1>::new(); r.add_usable(0,0x5000).unwrap();
        assert_eq!(r.reserve(0x1000,0x2000),Err(Error::Capacity));
        assert_eq!(r.remaining_frames(),5);
    }
}
