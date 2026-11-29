//! Fixed-capacity disjoint physical ranges. Changes are transactional on failure.
use crate::{Frame, PAGE_SIZE};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range { pub start: u64, pub end: u64 }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error { Invalid, Capacity, Overflow }
#[derive(Debug, Clone)]
pub struct Regions<const N: usize> { ranges: [Range; N], len: usize }
impl<const N: usize> Default for Regions<N> { fn default() -> Self { Self::new() } }
impl<const N: usize> Regions<N> {
    pub const fn new() -> Self { Self { ranges: [Range { start: 0, end: 0 }; N], len: 0 } }
    pub fn ranges(&self) -> &[Range] { &self.ranges[..self.len] }
    fn append(&mut self, r: Range) -> Result<(),Error> {
        if r.start >= r.end { return Ok(()); }
        if self.len > 0 && self.ranges[self.len-1].end >= r.start {
            let prev=&mut self.ranges[self.len-1]; prev.end=prev.end.max(r.end); return Ok(());
        }
        if self.len == N { return Err(Error::Capacity); }
        self.ranges[self.len]=r; self.len+=1; Ok(())
    }
    pub fn add_usable(&mut self, start: u64, end: u64) -> Result<(),Error> {
        if start > end { return Err(Error::Invalid); }
        if start == end { return Ok(()); }
        let start=start.checked_add(PAGE_SIZE-1).ok_or(Error::Overflow)? & !(PAGE_SIZE-1);
        let end=end & !(PAGE_SIZE-1);
        if start >= end { return Ok(()); }
        let mut out=Self::new(); let mut candidate=Some(Range{start,end});
        for &r in self.ranges() {
            if let Some(c)=candidate {
                if c.start <= r.start { out.append(c)?; candidate=None; }
            }
            out.append(r)?;
        }
        if let Some(c)=candidate { out.append(c)?; }
        *self=out; Ok(())
    }
    pub fn reserve(&mut self, start: u64, end: u64) -> Result<(),Error> {
        if start > end { return Err(Error::Invalid); }
        if start == end { return Ok(()); }
        let start=start & !(PAGE_SIZE-1);
        let end=end.checked_add(PAGE_SIZE-1).ok_or(Error::Overflow)? & !(PAGE_SIZE-1);
        let mut out=Self::new();
        for &r in self.ranges() {
            if end <= r.start || start >= r.end { out.append(r)?; }
            else {
                out.append(Range{start:r.start,end:start.min(r.end)})?;
                out.append(Range{start:end.max(r.start),end:r.end})?;
            }
        }
        *self=out; Ok(())
    }
    pub fn allocate(&mut self) -> Option<Frame> {
        if self.len == 0 { return None; }
        let frame=Frame(self.ranges[0].start);
        self.ranges[0].start+=PAGE_SIZE;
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
    pub fn remaining_frames(&self) -> u64 {
        self.ranges().iter().map(|r|(r.end-r.start)/PAGE_SIZE).sum()
    }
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
    fn capacity_failure_does_not_mutate() {
        let mut r=Regions::<1>::new(); r.add_usable(0,0x5000).unwrap();
        assert_eq!(r.reserve(0x1000,0x2000),Err(Error::Capacity));
        assert_eq!(r.remaining_frames(),5);
    }
}
