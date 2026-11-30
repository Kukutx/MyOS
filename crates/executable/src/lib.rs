#![no_std]
//! Allocation-free validation of static little-endian x86-64 ELF executables.
//! No address is dereferenced and no page is allocated during validation.
pub mod abi;
const PAGE:u64=4096;
const MAX_HEADERS:usize=128;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Header,Unsupported,Truncated,Overflow,Range,Alignment,Permissions,Overlap,Entry,Capacity}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Segment<'a>{
    pub address:u64,pub memory_size:u64,pub data:&'a[u8],
    pub writable:bool,pub executable:bool,
}
impl Segment<'_>{
    pub fn page_start(&self)->u64{self.address&!(PAGE-1)}
    /// Compute the aligned exclusive end for an arbitrary public descriptor.
    /// Both the byte end and the rounded end must be representable.
    pub fn checked_page_end(&self)->Result<u64,Error>{
        let end=self.address.checked_add(self.memory_size).ok_or(Error::Overflow)?;
        end.checked_add(PAGE-1).map(|n|n&!(PAGE-1)).ok_or(Error::Overflow)
    }
    /// Convenience for segments returned by a validated Image.
    /// Panics on unrepresentable geometry, including in release builds.
    /// Use checked_page_end for independently constructed descriptors.
    pub fn page_end(&self)->u64{self.checked_page_end().expect("unrepresentable segment page end")}
}
pub struct Image<'a,const N:usize>{entry:u64,segments:[Option<Segment<'a>>;N],len:usize}
impl<'a,const N:usize> Image<'a,N>{
    pub fn entry(&self)->u64{self.entry}
    pub fn segments(&self)->impl Iterator<Item=Segment<'a>>+'_ {self.segments[..self.len].iter().flatten().copied()}
    pub fn parse(bytes:&'a[u8],start:u64,end:u64)->Result<Self,Error>{
        fn get<const N:usize>(b:&[u8],o:usize)->Result<[u8;N],Error>{
            b.get(o..o.checked_add(N).ok_or(Error::Overflow)?).ok_or(Error::Truncated)?.try_into().map_err(|_|Error::Truncated)
        }
        let u16=|o|Ok::<_,Error>(u16::from_le_bytes(get(bytes,o)?));
        let u32=|o|Ok::<_,Error>(u32::from_le_bytes(get(bytes,o)?));
        let u64=|o|Ok::<_,Error>(u64::from_le_bytes(get(bytes,o)?));
        if bytes.len()<64{return Err(Error::Truncated);}
        if bytes[..7]!=[0x7f,b'E',b'L',b'F',2,1,1]||u16(52)?!=64{return Err(Error::Header);}
        if u16(16)?!=2||u16(18)?!=62||u32(20)?!=1||u16(54)?!=56{return Err(Error::Unsupported);}
        if start>=end||start%PAGE!=0||end%PAGE!=0{return Err(Error::Range);}
        let phoff=usize::try_from(u64(32)?).map_err(|_|Error::Overflow)?;
        let count=usize::from(u16(56)?);
        if count==0||count>MAX_HEADERS{return Err(Error::Capacity);}
        if phoff<64||phoff.checked_add(count*56).ok_or(Error::Overflow)?>bytes.len(){return Err(Error::Truncated);}
        let mut image=Self{entry:u64(24)?,segments:[None;N],len:0};
        for i in 0..count{
            let o=phoff+i*56;let kind=u32(o)?;
            // Reject dynamic linking, interpreters, TLS and executable stacks.
            // Ignore non-load metadata only when it has no runtime semantics.
            match kind{
                0|4|6|0x6474e550=>continue,
                0x6474e551=>{if u32(o+4)?&1!=0{return Err(Error::Permissions);}continue;}
                1=>{},
                _=>return Err(Error::Unsupported),
            }
            let flags=u32(o+4)?;
            if flags&!7!=0||flags&4==0||flags&3==3{return Err(Error::Permissions);}
            let offset=u64(o+8)?;let address=u64(o+16)?;
            let filesz=u64(o+32)?;let memsz=u64(o+40)?;let align=u64(o+48)?;
            if filesz>memsz{return Err(Error::Range);}
            if align>1&&(!align.is_power_of_two()||offset%align!=address%align){return Err(Error::Alignment);}
            if offset%PAGE!=address%PAGE{return Err(Error::Alignment);}
            let file_end=offset.checked_add(filesz).ok_or(Error::Overflow)?;
            let data=bytes.get(usize::try_from(offset).map_err(|_|Error::Overflow)?..
                usize::try_from(file_end).map_err(|_|Error::Overflow)?).ok_or(Error::Truncated)?;
            if memsz==0{continue;}
            let segment=Segment{address,memory_size:memsz,data,writable:flags&2!=0,executable:flags&1!=0};
            let rounded=segment.checked_page_end()?;
            if segment.page_start()<start||rounded>end{return Err(Error::Range);}
            if image.segments().any(|s|s.page_start()<rounded&&segment.page_start()<s.page_end()){return Err(Error::Overlap);}
            let slot=image.segments.get_mut(image.len).ok_or(Error::Capacity)?;
            *slot=Some(segment);image.len+=1;
        }
        // Entry must point into file-backed executable bytes, not padding/BSS.
        if !image.segments().any(|s|s.executable&&image.entry>=s.address&&
            image.entry-s.address<s.data.len() as u64){return Err(Error::Entry);}
        Ok(image)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    fn put(b:&mut[u8],o:usize,v:u64,n:usize){b[o..o+n].copy_from_slice(&v.to_le_bytes()[..n]);}
    fn elf()->[u8;512]{
        let mut b=[0;512];b[..7].copy_from_slice(&[0x7f,b'E',b'L',b'F',2,1,1]);
        for (o,v,n) in [(16,2,2),(18,62,2),(20,1,4),(24,0x2080,8),(32,64,8),(52,64,2),(54,56,2),(56,1,2),
            (64,1,4),(68,5,4),(72,128,8),(80,0x2080,8),(96,8,8),(104,16,8),(112,4096,8)]{put(&mut b,o,v,n);}
        b[128..136].fill(0x90);b
    }
    #[test]fn public_segment_geometry_is_checked_at_both_overflow_boundaries(){
        let top=u64::MAX&!(PAGE-1);
        let mut segment=Segment{address:top-PAGE,memory_size:PAGE,data:&[],writable:false,executable:false};
        assert_eq!(segment.checked_page_end(),Ok(top));
        assert_eq!(segment.page_end(),top);
        segment.memory_size+=1;
        assert_eq!(segment.checked_page_end(),Err(Error::Overflow));
        segment.address=u64::MAX;segment.memory_size=1;
        assert_eq!(segment.checked_page_end(),Err(Error::Overflow));
    }
    #[test]#[should_panic(expected="unrepresentable segment page end")]
    fn legacy_page_end_never_silently_wraps(){
        Segment{address:u64::MAX,memory_size:1,data:&[],writable:false,executable:false}.page_end();
    }
    #[test]fn validates_load_and_bss_geometry(){
        let b=elf();let image=Image::<2>::parse(&b,0x2000,0x4000).unwrap();
        let s=image.segments().next().unwrap();
        assert_eq!((image.entry(),s.page_start(),s.page_end(),s.data.len(),s.memory_size),(0x2080,0x2000,0x3000,8,16));
        assert!(s.executable&&!s.writable);
        for n in 0..136{assert!(Image::<2>::parse(&b[..n],0x2000,0x4000).is_err());}
        assert!(matches!(Image::<0>::parse(&b,0x2000,0x4000),Err(Error::Capacity)));
    }
    #[test]fn rejects_malformed_and_unsupported_images(){
        for (o,v,n,expected) in [
            (16,3,2,Error::Unsupported),(18,3,2,Error::Unsupported),(68,7,4,Error::Permissions),
            (104,7,8,Error::Range),(80,0x2081,8,Error::Alignment),(112,3,8,Error::Alignment),
            (24,0x2088,8,Error::Entry),(104,u64::MAX,8,Error::Overflow),(64,3,4,Error::Unsupported),
        ]{
            let mut b=elf();put(&mut b,o,v,n);
            assert!(matches!(Image::<2>::parse(&b,0x2000,0x4000),Err(e) if e==expected),"{o}");
        }
        let mut b=elf();b.copy_within(64..120,120);put(&mut b,56,2,2);
        // Keep entry in executable bytes; overlapping pages still rejected.
        assert!(matches!(Image::<2>::parse(&b,0x2000,0x4000),Err(Error::Overlap)));
    }
}
