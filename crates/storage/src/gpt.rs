//! Bounded, read-only GPT v1 discovery. Strict reads require both copies.
//! Explicit degraded inspection permits only read-only partition access.
//! Supports standard 128-byte entries, 128..=256 slots and 512..=4096-byte
//! power-of-two logical sectors. No repair, hybrid MBR, or table mutation.
use heimdall_hal::{BlockDevice,DeviceError};
use crate::{Geometry,crc32::{crc,crc_step},volume::{Access,Volume}};
const ENTRY:usize=128;
const MAX_ENTRIES:u32=256;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Device(DeviceError),Invalid,Unsupported,Checksum,Conflict,Capacity,Missing}
impl From<DeviceError> for Error{fn from(e:DeviceError)->Self{Self::Device(e)}}
fn u32_at(b:&[u8],i:usize)->u32{u32::from_le_bytes(b[i..i+4].try_into().unwrap())}
fn u64_at(b:&[u8],i:usize)->u64{u64::from_le_bytes(b[i..i+8].try_into().unwrap())}
fn guid(b:&[u8],i:usize)->[u8;16]{b[i..i+16].try_into().unwrap()}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
struct Header{first:u64,last:u64,disk:[u8;16],array:u64,count:u32,checksum:u32}
fn header(b:&mut[u8],current:u64,other:u64,blocks:u64)->Result<Header,Error>{
    if &b[..8]!=b"EFI PART"{return Err(Error::Invalid);}
    let size=u32_at(b,12) as usize;
    if !(92..=b.len()).contains(&size){return Err(Error::Invalid);}
    let expected=u32_at(b,16);b[16..20].fill(0);
    let actual=crc(&b[..size]);b[16..20].copy_from_slice(&expected.to_le_bytes());
    if actual!=expected{return Err(Error::Checksum);}
    if u32_at(b,8)!=0x0001_0000{return Err(Error::Unsupported);}
    if u32_at(b,20)!=0{return Err(Error::Invalid);}
    if u64_at(b,24)!=current||u64_at(b,32)!=other{return Err(Error::Invalid);}
    let h=Header{first:u64_at(b,40),last:u64_at(b,48),disk:guid(b,56),array:u64_at(b,72),count:u32_at(b,80),checksum:u32_at(b,88)};
    if u32_at(b,84)!=ENTRY as u32||!(128..=MAX_ENTRIES).contains(&h.count){return Err(Error::Unsupported);}
    let sectors=(u64::from(h.count)*ENTRY as u64).div_ceil(b.len() as u64);
    let end=h.array.checked_add(sectors).ok_or(Error::Invalid)?;
    // Even in degraded inspection the usable interval must leave room
    // for both entry arrays, not merely the array described by this copy.
    // The opposite array's exact LBA is unknown if its header is corrupt.
    let earliest=2+sectors;
    let latest=blocks.checked_sub(2+sectors).ok_or(Error::Invalid)?;
    if h.disk==[0;16]||h.first>h.last||h.first<earliest||h.last>latest||h.array<2||end>blocks-1{
        return Err(Error::Invalid);
    }
    if current==1{
        if end>h.first{return Err(Error::Invalid);}
    }else if h.array<=h.last{return Err(Error::Invalid);}
    Ok(h)
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Partition{
    slot:u32,kind:[u8;16],id:[u8;16],start:u64,end:u64,attributes:u64,name:[u16;36],
}
impl Partition{
    pub fn slot(self)->u32{self.slot}
    /// GUIDs are exposed in their original on-disk byte order.
    pub fn kind(self)->[u8;16]{self.kind}
    pub fn id(self)->[u8;16]{self.id}
    pub fn start(self)->u64{self.start}
    pub fn blocks(self)->u64{self.end-self.start+1}
    pub fn attributes(self)->u64{self.attributes}
    pub fn name(&self)->&[u16;36]{&self.name}
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Health{Healthy,PrimaryOnly(Error),BackupOnly(Error)}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct Table<const N:usize>{entries:[Option<Partition>;N],disk:[u8;16],geometry:Geometry,health:Health}
impl<const N:usize> Table<N>{
    /// Geometry is captured before reading. Both headers and both complete
    /// entry arrays must pass CRC and semantic validation before publication.
    pub fn read<D:BlockDevice+?Sized>(device:&mut D,scratch:&mut[u8])->Result<Self,Error>{
        let table=Self::inspect(device,scratch)?;
        match table.health{Health::Healthy=>Ok(table),Health::PrimaryOnly(e)|Health::BackupOnly(e)=>Err(e)}
    }
    /// Explicit forensic/recovery inspection. A single valid copy is usable
    /// only when the other has a structural or checksum error. I/O errors,
    /// unsupported formats, capacity errors and conflicting valid metadata
    /// never imply that the remaining copy is authoritative.
    pub fn inspect<D:BlockDevice+?Sized>(device:&mut D,scratch:&mut[u8])->Result<Self,Error>{
        let geometry=Geometry::capture(device);let size=geometry.block;let blocks=geometry.count;
        if !(512..=4096).contains(&size)||!size.is_power_of_two()||N>MAX_ENTRIES as usize{return Err(Error::Unsupported);}
        // Protective MBR, two headers, two minimum entry arrays and at
        // least one usable LBA. The number of array sectors depends on
        // logical geometry, not the historical 512-byte sector size.
        let minimum=4+2*(128*ENTRY as u64).div_ceil(size as u64);
        if blocks<minimum{return Err(Error::Unsupported);}
        if scratch.len()!=size{return Err(Error::Device(DeviceError::BufferTooSmall));}
        geometry.read(device,0,scratch)?;
        if scratch[510..512]!=[0x55,0xaa]{return Err(Error::Invalid);}
        let mut protective=false;
        for r in scratch[446..510].chunks_exact(16){
            if r[4]==0&&r[0]==0&&u32_at(r,8)==0&&u32_at(r,12)==0{continue;}
            if protective||r[4]!=0xee||r[0]!=0||u32_at(r,8)!=1||u64::from(u32_at(r,12))!=(blocks-1).min(u64::from(u32::MAX)){
                return Err(Error::Unsupported);
            }
            protective=true;
        }
        if !protective{return Err(Error::Invalid);}
        geometry.read(device,1,scratch)?;
        let primary=header(scratch,1,blocks-1,blocks);
        geometry.read(device,blocks-1,scratch)?;
        let backup=header(scratch,blocks-1,1,blocks);
        // Conflicting CRC-valid headers are not resolved by
        // choosing whichever entry array happens to be readable.
        if let (Ok(a),Ok(b))=(primary,backup){
            if (a.first,a.last,a.disk,a.count,a.checksum)!=(b.first,b.last,b.disk,b.count,b.checksum){
                return Err(Error::Conflict);
            }
        }
        let a=primary.and_then(|h|Self::read_entries(device,scratch,h,&geometry).map(|entries|(h,entries)));
        // A transport failure is never a degraded-table recovery signal.
        // Do not touch the second array after a failed device callback.
        if let Err(e @ Error::Device(_))=a{return Err(e);}
        let b=backup.and_then(|h|Self::read_entries(device,scratch,h,&geometry).map(|entries|(h,entries)));
        let (h,entries,health)=match (a,b){
            (Ok((a,x)),Ok((_,y)))=>{
                if x!=y{return Err(Error::Conflict);}
                (a,x,Health::Healthy)
            }
            (Ok((h,x)),Err(e @ (Error::Invalid|Error::Checksum)))=>(h,x,Health::PrimaryOnly(e)),
            (Err(e @ (Error::Invalid|Error::Checksum)),Ok((h,x)))=>(h,x,Health::BackupOnly(e)),
            // Preserve a non-recoverable error rather than hiding it.
            (Err(e),_) if !matches!(e,Error::Invalid|Error::Checksum)=>return Err(e),
            (_,Err(e)) if !matches!(e,Error::Invalid|Error::Checksum)=>return Err(e),
            (Err(e),Err(_))=>return Err(e),
            (Err(e),_)|(_,Err(e))=>return Err(e),
        };
        geometry.check(device)?;
        Ok(Self{entries,disk:h.disk,geometry,health})
    }
    fn read_entries<D:BlockDevice+?Sized>(device:&mut D,scratch:&mut[u8],h:Header,geometry:&Geometry)->Result<[Option<Partition>;N],Error>{
        let mut entries:[Option<Partition>;N]=[None;N];let mut len=0;
        let mut remaining=h.count as usize;let mut index=0u32;let mut lba=h.array;let mut checksum=u32::MAX;
        // A corrupt array can look like a semantic conflict or exceed the
        // caller's capacity. Read and checksum the complete bounded array
        // before reporting such errors, without allocating extra entries.
        let mut semantic=None;
        while remaining>0{
            geometry.read(device,lba,scratch)?;
            let n=remaining.min(scratch.len()/ENTRY);
            checksum=crc_step(checksum,&scratch[..n*ENTRY]);
            if semantic.is_none(){
                for r in scratch[..n*ENTRY].chunks_exact(ENTRY){
                    let slot=index;index+=1;
                    let kind=guid(r,0);if kind==[0;16]{continue;}
                    let id=guid(r,16);let start=u64_at(r,32);let end=u64_at(r,40);
                    let failure=if id==[0;16]||start>end||start<h.first||end>h.last{Some(Error::Invalid)}
                        else if entries[..len].iter().flatten().any(|p|p.id==id||(start<=p.end&&p.start<=end)){Some(Error::Conflict)}
                        else if len==N{Some(Error::Capacity)}else{None};
                    if let Some(e)=failure{semantic=Some(e);break;}
                    let mut name=[0u16;36];
                    for (i,c) in name.iter_mut().enumerate(){*c=u16::from_le_bytes([r[56+i*2],r[57+i*2]]);}
                    entries[len]=Some(Partition{slot,kind,id,start,end,attributes:u64_at(r,48),name});len+=1;
                }
            }
            remaining-=n;lba+=1;
        }
        if !checksum!=h.checksum{return Err(Error::Checksum);}
        if let Some(e)=semantic{return Err(e);}
        Ok(entries)
    }
    pub fn entries(&self)->impl Iterator<Item=&Partition>{self.entries.iter().flatten()}
    pub fn disk_id(&self)->[u8;16]{self.disk}
    pub fn health(&self)->Health{self.health}
    /// Slot refers to the original GPT entry index, not the compact list.
    /// A reported identity must match discovery; without one the caller
    /// still establishes media identity. Bit 60 (read-only for the
    /// Microsoft basic-data convention) is conservatively honored for all types.
    pub fn open<D:BlockDevice>(&self,device:D,slot:u32,access:Access)->Result<Volume<D>,Error>{
        let p=self.entries().find(|p|p.slot==slot).ok_or(Error::Missing)?;
        self.geometry.check(&device)?;
        if access==Access::ReadWrite&&(self.health!=Health::Healthy||p.attributes&(1u64<<60)!=0){return Err(Error::Unsupported);}
        Ok(Volume::new_bound(device,p.start,p.blocks(),access,self.geometry)?)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::{RamDisk,snapshot::Snapshot};
    const BLOCKS:usize=100;
    fn put32(b:&mut[u8],i:usize,v:u32){b[i..i+4].copy_from_slice(&v.to_le_bytes());}
    fn put64(b:&mut[u8],i:usize,v:u64){b[i..i+8].copy_from_slice(&v.to_le_bytes());}
    fn headers(bytes:&mut[u8]){
        let sum=crc(&bytes[2*512..34*512]);
        bytes.copy_within(2*512..34*512,67*512);
        for (current,other,array) in [(1,99,2),(99,1,67)]{
            let h=&mut bytes[current*512..(current+1)*512];h.fill(0);
            h[..8].copy_from_slice(b"EFI PART");put32(h,8,0x10000);put32(h,12,92);
            put64(h,24,current as u64);put64(h,32,other as u64);
            put64(h,40,34);put64(h,48,66);h[56]=9;put64(h,72,array);
            put32(h,80,128);put32(h,84,128);put32(h,88,sum);
            let sum=crc(&h[..92]);put32(h,16,sum);
        }
    }
    fn fixture()->[u8;BLOCKS*512]{
        let mut b=[0;BLOCKS*512];b[510..512].copy_from_slice(&[0x55,0xaa]);b[450]=0xee;put32(&mut b,454,1);put32(&mut b,458,99);
        let r=&mut b[2*512+7*128..2*512+8*128];r[0]=1;r[16]=2;put64(r,32,34);put64(r,40,41);r[56]=b'a';
        let r=&mut b[2*512+8*128..2*512+9*128];r[0]=1;r[16]=3;put64(r,32,42);put64(r,40,66);put64(r,48,1<<60);
        headers(&mut b);b
    }
    fn read<const N:usize>(b:&mut[u8])->Result<Table<N>,Error>{
        Table::read(&mut RamDisk::new(b,512).unwrap(),&mut[0;512])
    }
    struct Changing<'a>{disk:RamDisk<'a>,reads:usize,change_at:usize,identity:u128}
    impl heimdall_hal::Device for Changing<'_>{
        fn name(&self)->&str{"gpt-changing"}
        fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
    }
    impl BlockDevice for Changing<'_>{
        fn block_size(&self)->usize{self.disk.block_size()}
        fn block_count(&self)->u64{self.disk.block_count()}
        fn media_identity(&self)->Option<u128>{Some(self.identity)}
        fn read_block(&mut self,i:u64,out:&mut[u8])->Result<(),DeviceError>{
            self.disk.read_block(i,out)?;self.reads+=1;
            if self.reads==self.change_at{self.identity+=1;}
            Ok(())
        }
        fn write_block(&mut self,i:u64,data:&[u8])->Result<(),DeviceError>{self.disk.write_block(i,data)}
        fn flush(&mut self)->Result<(),DeviceError>{self.disk.flush()}
    }
    #[test]fn every_gpt_read_stops_on_same_geometry_replacement(){
        // Protective MBR, two headers, two 32-sector entry arrays.
        for change_at in 1..=67{
            let mut bytes=fixture();
            let mut disk=Changing{disk:RamDisk::new(&mut bytes,512).unwrap(),reads:0,change_at,identity:10};
            assert_eq!(Table::<2>::inspect(&mut disk,&mut[0;512]),Err(Error::Device(DeviceError::NotReady)));
            assert_eq!(disk.reads,change_at);
        }
        let mut bytes=fixture();
        let mut disk=Changing{disk:RamDisk::new(&mut bytes,512).unwrap(),reads:0,change_at:0,identity:10};
        let table=Table::<2>::read(&mut disk,&mut[0;512]).unwrap();
        disk.identity=11;
        assert!(matches!(table.open(disk,7,Access::ReadOnly),Err(Error::Device(DeviceError::NotReady))));
    }
    #[test]fn opening_gpt_does_not_adopt_a_new_identity_between_checks(){
        use core::cell::Cell;
        struct Switching<'a>{disk:RamDisk<'a>,samples:Cell<usize>,switch:usize}
        impl heimdall_hal::Device for Switching<'_>{
            fn name(&self)->&str{"switching"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for Switching<'_>{
            fn block_size(&self)->usize{512}
            fn block_count(&self)->u64{BLOCKS as u64}
            fn media_identity(&self)->Option<u128>{
                let n=self.samples.get();self.samples.set(n+1);
                Some(if n<self.switch{10}else{11})
            }
            fn read_block(&mut self,i:u64,out:&mut[u8])->Result<(),DeviceError>{self.disk.read_block(i,out)}
            fn write_block(&mut self,i:u64,data:&[u8])->Result<(),DeviceError>{self.disk.write_block(i,data)}
            fn flush(&mut self)->Result<(),DeviceError>{self.disk.flush()}
        }
        let mut bytes=fixture();
        let mut disk=Switching{disk:RamDisk::new(&mut bytes,512).unwrap(),samples:Cell::new(0),switch:usize::MAX};
        let t=Table::<2>::read(&mut disk,&mut[0;512]).unwrap();
        disk.switch=disk.samples.get()+1;
        assert!(matches!(t.open(disk,7,Access::ReadWrite),Err(Error::Device(DeviceError::NotReady))));
    }
    #[test]fn both_valid_copies_and_partition_volume(){
        let mut b=fixture();let mut disk=RamDisk::new(&mut b,512).unwrap();
        let t=Table::<2>::read(&mut disk,&mut[0;512]).unwrap();
        let p=t.entries().next().unwrap();assert_eq!((p.slot(),p.start(),p.blocks(),p.name()[0]),(7,34,8,97));
        let mut other=fixture();
        assert!(matches!(t.open(RamDisk::new(&mut other,512).unwrap(),7,Access::ReadWrite),Err(Error::Device(DeviceError::NotReady))));
        // The rejected open consumes its device, so test write policy
        // using another freshly discovered live instance.
        {
            let mut other=RamDisk::new(&mut other,512).unwrap();
            let table=Table::<2>::read(&mut other,&mut[0;512]).unwrap();
            assert!(matches!(table.open(other,8,Access::ReadWrite),Err(Error::Unsupported)));
        }
        let v=t.open(disk,7,Access::ReadWrite).unwrap();
        let mut s=Snapshot::<_,512>::new(v,0,4).unwrap();s.commit(b"proof").unwrap();
        let mut out=[0;512];assert_eq!(s.load(&mut out),Ok(Some(5)));
        let mut disk=s.into_device().into_device();
        assert_eq!(Table::<2>::read(&mut disk,&mut out).unwrap(),t);drop(disk);
        assert!(b[42*512..67*512].iter().all(|v|*v==0));
    }
    #[test]fn native_4k_sectors_use_their_own_logical_geometry(){
        const B:usize=4096;
        // A 16-sector disk has 4 sectors per entry array, rather than 32.
        let mut bytes=[0u8;16*B];
        bytes[510..512].copy_from_slice(&[0x55,0xaa]);bytes[450]=0xee;
        put32(&mut bytes,454,1);put32(&mut bytes,458,15);
        let r=&mut bytes[2*B..2*B+ENTRY];r[0]=1;r[16]=2;
        put64(r,32,6);put64(r,40,10);
        let sum=crc(&bytes[2*B..6*B]);
        bytes.copy_within(2*B..6*B,11*B);
        for (current,other,array) in [(1usize,15u64,2u64),(15,1,11)]{
            let h=&mut bytes[current*B..(current+1)*B];
            h[..8].copy_from_slice(b"EFI PART");put32(h,8,0x10000);put32(h,12,92);
            put64(h,24,current as u64);put64(h,32,other);
            put64(h,40,6);put64(h,48,10);h[56]=9;put64(h,72,array);
            put32(h,80,128);put32(h,84,128);put32(h,88,sum);
            let sum=crc(&h[..92]);put32(h,16,sum);
        }
        let mut disk=RamDisk::new(&mut bytes,B).unwrap();let mut scratch=[0;B];
        let t=Table::<1>::read(&mut disk,&mut scratch).unwrap();
        let p=t.entries().next().unwrap();assert_eq!((p.start(),p.blocks()),(6,5));
        let v=t.open(disk,0,Access::ReadWrite).unwrap();
        let mut snapshot=Snapshot::<_,B>::new(v,0,2).unwrap();
        snapshot.commit(b"4kn").unwrap();assert_eq!(snapshot.load(&mut scratch),Ok(Some(3)));
        assert_eq!(&scratch[..3],b"4kn");
        let mut disk=snapshot.into_device().into_device();
        assert_eq!(Table::<1>::read(&mut disk,&mut scratch).unwrap(),t);
        let mut small=RamDisk::new(&mut bytes[..11*B],B).unwrap();
        assert_eq!(Table::<1>::read(&mut small,&mut scratch),Err(Error::Unsupported));
    }
    #[test]fn degraded_header_must_reserve_both_entry_arrays(){
        // Each surviving header and entry array has a valid CRC, but
        // its advertised usable interval consumes the opposite array.
        for (current,other,offset,value) in [(1usize,99usize,48usize,67u64),(99,1,40,33)]{
            let mut b=fixture();
            let h=&mut b[current*512..(current+1)*512];
            put64(h,offset,value);put32(h,16,0);
            let sum=crc(&h[..92]);put32(h,16,sum);
            b[other*512+16]^=1;
            let mut disk=RamDisk::new(&mut b,512).unwrap();
            assert!(Table::<2>::inspect(&mut disk,&mut[0;512]).is_err());
        }
        // Exercise the same geometry rule directly with native 4K sectors
        // and a larger, 256-entry array. Exact boundaries remain valid.
        let mut h=[0u8;4096];
        h[..8].copy_from_slice(b"EFI PART");put32(&mut h,8,0x10000);put32(&mut h,12,92);
        put64(&mut h,24,1);put64(&mut h,32,31);
        put64(&mut h,40,10);put64(&mut h,48,22);h[56]=9;put64(&mut h,72,2);
        put32(&mut h,80,256);put32(&mut h,84,128);
        let sum=crc(&h[..92]);put32(&mut h,16,sum);
        assert!(header(&mut h,1,31,32).is_ok());
        put64(&mut h,48,23);put32(&mut h,16,0);
        let sum=crc(&h[..92]);put32(&mut h,16,sum);
        assert_eq!(header(&mut h,1,31,32),Err(Error::Invalid));
    }
    #[test]fn degraded_inspection_never_grants_write_access(){
        for (offset,expected) in [
            (512+16,Health::BackupOnly(Error::Checksum)),
            (99*512+16,Health::PrimaryOnly(Error::Checksum)),
            (2*512+7*128+56,Health::BackupOnly(Error::Checksum)),
            (67*512+7*128+56,Health::PrimaryOnly(Error::Checksum)),
        ]{
            let mut b=fixture();b[offset]^=1;
            assert_eq!(read::<2>(&mut b),Err(Error::Checksum));
            let mut disk=RamDisk::new(&mut b,512).unwrap();let mut scratch=[0;512];
            let t=Table::<2>::inspect(&mut disk,&mut scratch).unwrap();
            assert_eq!(t.health(),expected);assert_eq!(t.entries().count(),2);
            assert!(matches!(t.open(disk,7,Access::ReadWrite),Err(Error::Unsupported)));
            let mut disk=RamDisk::new(&mut b,512).unwrap();
            let t=Table::<2>::inspect(&mut disk,&mut scratch).unwrap();
            let mut v=t.open(disk,7,Access::ReadOnly).unwrap();
            assert_eq!(v.read_block(0,&mut scratch),Ok(()));
            assert_eq!(v.write_block(0,&scratch),Err(DeviceError::Unsupported));
        }
        let mut b=fixture();b[512+16]^=1;b[99*512+16]^=1;
        assert_eq!(Table::<2>::inspect(&mut RamDisk::new(&mut b,512).unwrap(),&mut[0;512]),Err(Error::Checksum));
        let mut b=fixture();b[99*512+56]=10;put32(&mut b,99*512+16,0);
        let sum=crc(&b[99*512..99*512+92]);put32(&mut b,99*512+16,sum);
        assert_eq!(Table::<2>::inspect(&mut RamDisk::new(&mut b,512).unwrap(),&mut[0;512]),Err(Error::Conflict));
        let mut b=fixture();b[512+16]^=1;
        assert_eq!(Table::<1>::inspect(&mut RamDisk::new(&mut b,512).unwrap(),&mut[0;512]),Err(Error::Capacity));
    }
    #[test]fn crc_failure_takes_precedence_over_untrusted_semantic_fields(){
        let mut b=fixture();
        // A bit flip creates a duplicate partition GUID in one copy.
        b[2*512+8*128+16]=2;
        assert_eq!(read::<2>(&mut b),Err(Error::Checksum));
        let t=Table::<2>::inspect(&mut RamDisk::new(&mut b,512).unwrap(),&mut[0;512]).unwrap();
        assert_eq!(t.health(),Health::BackupOnly(Error::Checksum));
        // A fabricated third record exceeds capacity, but only in the
        // damaged array. The surviving table remains readable.
        let mut b=fixture();
        put64(&mut b,2*512+8*128+40,65);headers(&mut b);
        let r=&mut b[2*512+9*128..2*512+10*128];
        r[0]=1;r[16]=4;put64(r,32,66);put64(r,40,66);
        assert_eq!(read::<2>(&mut b),Err(Error::Checksum));
        let t=Table::<2>::inspect(&mut RamDisk::new(&mut b,512).unwrap(),&mut[0;512]).unwrap();
        assert_eq!(t.health(),Health::BackupOnly(Error::Checksum));
        // Revision bits cannot masquerade as an unsupported valid header.
        let mut b=fixture();b[512+8]^=1;
        assert_eq!(read::<2>(&mut b),Err(Error::Checksum));
        assert_eq!(Table::<2>::inspect(&mut RamDisk::new(&mut b,512).unwrap(),&mut[0;512]).unwrap().health(),Health::BackupOnly(Error::Checksum));
        // The same unsupported revision with a valid CRC must fail closed.
        put32(&mut b,512+16,0);let sum=crc(&b[512..512+92]);put32(&mut b,512+16,sum);
        assert_eq!(Table::<2>::inspect(&mut RamDisk::new(&mut b,512).unwrap(),&mut[0;512]),Err(Error::Unsupported));
    }
    #[test]fn rejects_corrupt_conflicting_and_overlapping_tables(){
        let mut b=fixture();assert_eq!(read::<1>(&mut b),Err(Error::Capacity));
        b[512+16]^=1;assert_eq!(read::<2>(&mut b),Err(Error::Checksum));
        let mut b=fixture();b[67*512+7*128+56]^=1;assert_eq!(read::<2>(&mut b),Err(Error::Checksum));
        let mut b=fixture();put64(&mut b,2*512+8*128+32,41);headers(&mut b);
        assert_eq!(read::<2>(&mut b),Err(Error::Conflict));
        let mut b=fixture();b[2*512+8*128+16]=2;headers(&mut b);
        assert_eq!(read::<2>(&mut b),Err(Error::Conflict));
        let mut b=fixture();b[99*512+56]=10;put32(&mut b,99*512+16,0);
        let sum=crc(&b[99*512..99*512+92]);put32(&mut b,99*512+16,sum);
        assert_eq!(read::<2>(&mut b),Err(Error::Conflict));
    }
}
