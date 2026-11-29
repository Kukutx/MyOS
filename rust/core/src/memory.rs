//! Allocation policy independent of the MMU. The caller must supply an exclusively
//! owned, usable physical range with all boot/kernel/device reservations removed.
pub const PAGE_SIZE: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame(pub u64);

#[derive(Debug)]
pub struct FrameAllocator {
    next: u64,
    end: u64,
}

impl FrameAllocator {
    pub fn new(start: u64, end: u64) -> Option<Self> {
        let next = start.checked_add(PAGE_SIZE - 1)? & !(PAGE_SIZE - 1);
        let end = end & !(PAGE_SIZE - 1);
        (next <= end).then_some(Self { next, end })
    }

    pub fn allocate(&mut self) -> Option<Frame> {
        if self.next >= self.end { return None; }
        let frame = Frame(self.next);
        self.next = self.next.checked_add(PAGE_SIZE)?;
        Some(frame)
    }

    pub fn remaining(&self) -> u64 { (self.end - self.next) / PAGE_SIZE }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aligns_and_exhausts() {
        let mut a = FrameAllocator::new(1, 0x3001).unwrap();
        assert_eq!(a.allocate(), Some(Frame(0x1000)));
        assert_eq!(a.allocate(), Some(Frame(0x2000)));
        assert_eq!(a.allocate(), None);
    }
    #[test]
    fn rejects_invalid_ranges() {
        assert!(FrameAllocator::new(0x2000, 0x1000).is_none());
        assert!(FrameAllocator::new(u64::MAX, u64::MAX).is_none());
    }
}
