#![no_std]
#![forbid(unsafe_code)]
//! Bounded, zero-copy Multiboot2 decoding. No physical pointer dereferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error { Truncated, Invalid, MissingEnd, InvalidMemoryMap }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryRegion { pub start: u64, pub length: u64, pub kind: u32 }
impl MemoryRegion { pub fn available(self) -> bool { self.kind == 1 } }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Module { pub start: u64, pub end: u64 }
pub struct BootInfo<'a> { bytes: &'a [u8] }
fn u32_at(b: &[u8], i: usize) -> u32 { u32::from_le_bytes(b[i..i+4].try_into().unwrap()) }
fn u64_at(b: &[u8], i: usize) -> u64 { u64::from_le_bytes(b[i..i+8].try_into().unwrap()) }
impl<'a> BootInfo<'a> {
    pub fn parse(b: &'a [u8]) -> Result<Self, Error> {
        if b.len() < 16 { return Err(Error::Truncated); }
        let total = u32_at(b, 0) as usize;
        if total < 16 || total % 8 != 0 || u32_at(b,4) != 0 { return Err(Error::Invalid); }
        let bytes = b.get(..total).ok_or(Error::Truncated)?;
        let mut i = 8;
        while i < total {
            if total - i < 8 { return Err(Error::Truncated); }
            let kind = u32_at(bytes, i);
            let size = u32_at(bytes, i+4) as usize;
            if size < 8 || size > total - i { return Err(Error::Invalid); }
            if kind == 0 {
                if size != 8 || i+8 != total { return Err(Error::Invalid); }
                return Ok(Self { bytes });
            }
            if kind == 6 {
                if size < 16 { return Err(Error::InvalidMemoryMap); }
                let stride = u32_at(bytes, i+8) as usize;
                if stride < 24 || (size-16) % stride != 0 || u32_at(bytes,i+12) != 0 { return Err(Error::InvalidMemoryMap); }
                for entry in bytes[i+16..i+size].chunks_exact(stride) {
                    if u64_at(entry,0).checked_add(u64_at(entry,8)).is_none() { return Err(Error::InvalidMemoryMap); }
                }
            }
            if kind == 3 {
                if size < 17 || u32_at(bytes,i+8) > u32_at(bytes,i+12) { return Err(Error::Invalid); }
                let command=&bytes[i+16..i+size];
                let end=command.iter().position(|b|*b==0).ok_or(Error::Invalid)?;
                if core::str::from_utf8(&command[..end]).is_err(){return Err(Error::Invalid);}
            }
            let step = size.checked_add(7).ok_or(Error::Invalid)? & !7;
            i = i.checked_add(step).ok_or(Error::Invalid)?;
            if i > total { return Err(Error::Truncated); }
        }
        Err(Error::MissingEnd)
    }
    pub fn total_size(&self) -> usize { self.bytes.len() }
    fn tags(&self) -> impl Iterator<Item=(u32, &'a [u8])> + '_ {
        let mut i = 8;
        core::iter::from_fn(move || {
            if i >= self.bytes.len() { return None; }
            let kind = u32_at(self.bytes,i);
            let size = u32_at(self.bytes,i+4) as usize;
            let tag = &self.bytes[i..i+size];
            i += (size+7) & !7;
            Some((kind,tag))
        })
    }
    pub fn memory_regions(&self) -> impl Iterator<Item=MemoryRegion> + '_ {
        self.tags().filter(|(k,_)| *k == 6).flat_map(|(_,tag)| {
            let stride = u32_at(tag,8) as usize;
            tag[16..].chunks_exact(stride).map(|e| MemoryRegion { start: u64_at(e,0), length: u64_at(e,8), kind: u32_at(e,16) })
        })
    }
    pub fn modules(&self) -> impl Iterator<Item=Module> + '_ {
        self.tags().filter(|(k,_)| *k == 3).map(|(_,t)| Module { start: u32_at(t,8) as u64, end: u32_at(t,12) as u64 })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valid_and_malformed_map() {
        let mut b=[0u8;56];
        b[0..4].copy_from_slice(&56u32.to_le_bytes());
        b[8..12].copy_from_slice(&6u32.to_le_bytes());
        b[12..16].copy_from_slice(&40u32.to_le_bytes());
        b[16..20].copy_from_slice(&24u32.to_le_bytes());
        b[24..32].copy_from_slice(&0x100000u64.to_le_bytes());
        b[32..40].copy_from_slice(&0x400000u64.to_le_bytes());
        b[40..44].copy_from_slice(&1u32.to_le_bytes());
        b[52..56].copy_from_slice(&8u32.to_le_bytes());
        let info=BootInfo::parse(&b).unwrap();
        assert_eq!(info.memory_regions().next().unwrap().length,0x400000);
        b[44]=1; // Unused memory-map field is not interpreted.
        assert!(BootInfo::parse(&b).is_ok());
        b[44]=0;
        b[16]=0;
        assert!(matches!(BootInfo::parse(&b),Err(Error::InvalidMemoryMap)));
    }
    #[test]
    fn module_requires_a_terminated_command_line() {
        let mut b=[0u8;40];
        b[0..4].copy_from_slice(&40u32.to_le_bytes());
        b[8..12].copy_from_slice(&3u32.to_le_bytes());
        b[12..16].copy_from_slice(&17u32.to_le_bytes());
        b[16..20].copy_from_slice(&0x1000u32.to_le_bytes());
        b[20..24].copy_from_slice(&0x2000u32.to_le_bytes());
        b[36..40].copy_from_slice(&8u32.to_le_bytes());
        assert_eq!(BootInfo::parse(&b).unwrap().modules().next(),Some(Module{start:0x1000,end:0x2000}));
        b[24]=b'x';
        assert!(matches!(BootInfo::parse(&b),Err(Error::Invalid)));
    }
    #[test]
    fn truncation_and_bad_end() {
        let mut b=[0u8;16]; b[0]=16; b[12]=8;
        assert!(BootInfo::parse(&b).is_ok());
        assert!(matches!(BootInfo::parse(&b[..15]),Err(Error::Truncated)));
        b[12]=0;
        assert!(BootInfo::parse(&b).is_err());
    }
}
