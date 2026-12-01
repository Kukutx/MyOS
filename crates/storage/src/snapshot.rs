//! Two-bank checksummed snapshots on an exclusively owned block device.
//! A commit invalidates the inactive header, writes payload, flushes, then
//! publishes the new header and flushes again. Requires ordered durable flushes.
use heimdall_hal::{BlockDevice,DeviceError};
use crate::{Binding,Geometry};
const MAGIC:&[u8;8]=b"HMDLSNP1";
const HEADER:usize=32;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Geometry,TooLarge,BufferTooSmall,Corrupt,Conflict,GenerationExhausted,Device(DeviceError)}
impl From<DeviceError> for Error{fn from(e:DeviceError)->Self{Self::Device(e)}}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct Header{generation:u64,length:usize,crc:u32}
/// Content revision of a successfully loaded or committed snapshot.
/// Includes the generation, length and checksum, not a media identity or
/// authentication token. A blank store has no generation.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct Revision(Option<Header>);
impl Revision{
    pub fn generation(self)->Option<u64>{self.0.map(|h|h.generation)}
}
#[derive(Clone,Copy)]
enum Bank{Blank,Invalid,Valid(Header)}
use crate::crc32::{crc,crc_step};
pub struct Snapshot<D,const B:usize>{device:D,binding:Binding,start:u64,bank_blocks:u64,capacity:usize,recovery_required:bool}
impl<D:BlockDevice,const B:usize> Snapshot<D,B>{
    pub fn new(device:D,start:u64,bank_blocks:u64)->Result<Self,Error>{
        let geometry=Geometry::capture(&device);
        if !(HEADER..=4096).contains(&B)||geometry.block!=B||bank_blocks<2{return Err(Error::Geometry);}
        let end=bank_blocks.checked_mul(2).and_then(|n|start.checked_add(n)).ok_or(Error::Geometry)?;
        let capacity=usize::try_from(bank_blocks-1).ok().and_then(|n|n.checked_mul(B)).filter(|n|*n<=16*1024*1024).ok_or(Error::Geometry)?;
        if end>geometry.count{return Err(Error::Geometry);}
        geometry.check(&device)?;
        Ok(Self{device,binding:Binding::new(geometry),start,bank_blocks,capacity,recovery_required:false})
    }
    pub fn capacity(&self)->usize{self.capacity}
    /// A mutation began but did not complete its durable publication.
    /// Recover the device and reopen the snapshot before further operations.
    pub fn recovery_required(&self)->bool{self.recovery_required}
    /// An observed invalid backing state requires reconstructing the binding,
    /// even when no publication was attempted.
    pub fn invalidated(&self)->bool{self.binding.invalidated()}
    /// Check cached device state without issuing disk I/O. Filesystem caches
    /// use this before exposing data or accepting a no-op mutation.
    pub fn check_ready(&self)->Result<(),Error>{
        if self.recovery_required{return Err(Error::Device(DeviceError::NotReady));}
        Ok(self.binding.check(&self.device)?)
    }
    /// Reject a known write denial without a read or publication attempt.
    /// A later device failure is still handled by the normal recovery rules.
    pub fn check_writable(&self)->Result<(),Error>{
        self.check_ready()?;
        self.binding.guarded(||{
            let result=self.device.check_write_access();
            let state=self.binding.check(&self.device);
            result.and(state)
        })?;
        Ok(())
    }
    pub fn into_device(self)->D{self.device}
    fn base(&self,bank:usize)->u64{self.start+bank as u64*self.bank_blocks}
    fn header(&mut self,bank:usize)->Result<Bank,Error>{
        let base=self.base(bank);let mut buf=[0u8;B];
        self.binding.read(&mut self.device,base,&mut buf)?;
        if buf.iter().all(|b|*b==0){return Ok(Bank::Blank);}
        if &buf[..8]!=MAGIC||crc(&buf[..28])!=u32::from_le_bytes(buf[28..32].try_into().unwrap()){return Ok(Bank::Invalid);}
        let generation=u64::from_le_bytes(buf[8..16].try_into().unwrap());
        let Some(length)=usize::try_from(u64::from_le_bytes(buf[16..24].try_into().unwrap())).ok().filter(|n|*n<=self.capacity)else{return Ok(Bank::Invalid);};
        let expected=u32::from_le_bytes(buf[24..28].try_into().unwrap());
        if generation==0{return Ok(Bank::Invalid);}
        Ok(Bank::Valid(Header{generation,length,crc:expected}))
    }
    // Read each candidate once. A too-small output is not written, but
    // checksum verification still distinguishes a corrupt newer generation.
    fn payload(&mut self,bank:usize,h:Header,mut out:Option<&mut[u8]>)->Result<bool,Error>{
        let base=self.base(bank);let mut buf=[0u8;B];
        let mut done=0;let mut index=1;let mut check=u32::MAX;
        while done<h.length{
            self.binding.read(&mut self.device,base+index,&mut buf)?;
            let n=(h.length-done).min(B);
            check=crc_step(check,&buf[..n]);
            if let Some(dst)=out.as_deref_mut(){
                if dst.len()>=h.length{dst[done..done+n].copy_from_slice(&buf[..n]);}
            }
            done+=n;index+=1;
        }
        Ok(!check==h.crc)
    }
    fn latest(&mut self,mut out:Option<&mut[u8]>)->Result<Option<(usize,Header)>,Error>{
        // Read both headers before touching payloads. Normal recovery reads
        // only the newest generation, not both banks and then the winner again.
        let a=self.header(0)?;let b=self.header(1)?;
        let mut candidates=[None,None];
        match(a,b){
            (Bank::Valid(a),Bank::Valid(b))=>{
                if a.generation>=b.generation{candidates=[Some((0,a)),Some((1,b))];}
                else{candidates=[Some((1,b)),Some((0,a))];}
            }
            (Bank::Valid(a),_)=>candidates[0]=Some((0,a)),
            (_,Bank::Valid(b))=>candidates[0]=Some((1,b)),
            (Bank::Blank,Bank::Blank)=>return Ok(None),
            _=>return Err(Error::Corrupt),
        }
        for i in 0..2{
            let Some((bank,h))=candidates[i]else{continue;};
            if !self.payload(bank,h,out.as_deref_mut())?{continue;}
            if i==0{
                // Equal generations are ambiguous only when both payloads
                // are valid. Do not copy the second candidate over the first.
                if let Some((other,second))=candidates[1]{
                    if h.generation==second.generation&&self.payload(other,second,None)?{
                        return Err(Error::Corrupt);
                    }
                }
            }
            return Ok(Some((bank,h)));
        }
        Err(Error::Corrupt)
    }
    /// None means both headers are blank. Invalid nonblank media is not formatted implicitly.
    /// On any error, output contents are unspecified.
    pub fn load(&mut self,out:&mut[u8])->Result<Option<usize>,Error>{
        self.load_versioned(out).map(|(len,_)|len)
    }
    /// Return the revision of the same validated payload copied into out.
    /// No second disk scan is required. Output is unspecified on error.
    pub fn load_versioned(&mut self,out:&mut[u8])->Result<(Option<usize>,Revision),Error>{
        self.check_ready()?;
        let Some((_,h))=self.latest(Some(out))?else{return Ok((None,Revision(None)));};
        if out.len()<h.length{return Err(Error::BufferTooSmall);}
        Ok((Some(h.length),Revision(Some(h))))
    }
    /// Once publication starts, any write/flush failure makes the result
    /// potentially ambiguous. Preserve the first error and disable this
    /// instance; callers must recover the device and reopen it. A failure
    /// during preflight or a read-only scan does not require publication
    /// recovery; an observed backing-state change still retires the binding.
    pub fn commit(&mut self,data:&[u8])->Result<u64,Error>{
        self.commit_impl(data,None).map(|h|h.generation)
    }
    /// Publish only if the latest valid snapshot still matches the revision
    /// read by the caller. A mismatch performs no writes and returns Conflict.
    /// Requires the same exclusive-device/ordered-flush contract as commit.
    pub fn commit_if(&mut self,expected:Revision,data:&[u8])->Result<Revision,Error>{
        self.commit_impl(data,Some(expected)).map(|h|Revision(Some(h)))
    }
    fn commit_impl(&mut self,data:&[u8],expected:Option<Revision>)->Result<Header,Error>{
        self.check_ready()?;
        if data.len()>self.capacity{return Err(Error::TooLarge);}
        self.check_writable()?;
        let latest=self.latest(None)?;
        if expected.is_some_and(|r|r!=Revision(latest.map(|(_,h)|h))){return Err(Error::Conflict);}
        let (bank,generation)=match latest{None=>(0,1),Some((b,h))=>(1-b,h.generation.checked_add(1).ok_or(Error::GenerationExhausted)?)};
        let header=Header{generation,length:data.len(),crc:crc(data)};
        let base=self.base(bank);let mut buf=[0u8;B];
        // The preflight scan can itself reveal a new write restriction.
        // Do not arm recovery for a denial observed before publication.
        self.check_writable()?;
        // Arm before the first potentially mutating device callback. This
        // also covers a device panic caught by an embedding caller.
        self.recovery_required=true;
        self.binding.write(&mut self.device,base,&buf)?;self.binding.flush(&mut self.device)?;
        for (i,chunk) in data.chunks(B).enumerate(){
            buf.fill(0);buf[..chunk.len()].copy_from_slice(chunk);
            self.binding.write(&mut self.device,base+1+i as u64,&buf)?;
        }
        self.binding.flush(&mut self.device)?;
        buf.fill(0);buf[..8].copy_from_slice(MAGIC);buf[8..16].copy_from_slice(&generation.to_le_bytes());
        buf[16..24].copy_from_slice(&(header.length as u64).to_le_bytes());buf[24..28].copy_from_slice(&header.crc.to_le_bytes());
        let header_crc=crc(&buf[..28]);buf[28..32].copy_from_slice(&header_crc.to_le_bytes());
        self.binding.write(&mut self.device,base,&buf)?;self.binding.flush(&mut self.device)?;
        self.recovery_required=false;Ok(header)
    }
}
#[cfg(test)]
mod tests{
    use super::*;use crate::RamDisk;
    #[test]fn published_headers_carry_the_heimdall_format_identifier(){
        let mut disk=[0u8;64*8];
        Snapshot::<_,64>::new(RamDisk::new(&mut disk,64).unwrap(),0,4).unwrap().commit(b"payload").unwrap();
        assert!([&disk[..8],&disk[256..264]].iter().any(|h|*h==b"HMDLSNP1"));
        let mut other=disk;other[..8].copy_from_slice(b"XXXXSNP1");other[256..264].copy_from_slice(b"XXXXSNP1");
        let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut other,64).unwrap(),0,4).unwrap();
        assert_eq!(s.load(&mut[0;64]),Err(Error::Corrupt),"a foreign identifier is not a valid bank");
    }
    #[test]fn standard_crc_and_incremental_equivalence(){
        assert_eq!(crc(b"123456789"),0xcbf43926);
        assert_eq!(!crc_step(crc_step(u32::MAX,b"1234"),b"56789"),0xcbf43926);
        assert_eq!(crc(b""),0);
    }
    struct Counted<'a>{disk:RamDisk<'a>,reads:[usize;8]}
    impl heimdall_hal::Device for Counted<'_>{
        fn name(&self)->&str{"counted"}
        fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
    }
    impl BlockDevice for Counted<'_>{
        fn block_size(&self)->usize{self.disk.block_size()}
        fn block_count(&self)->u64{self.disk.block_count()}
        fn read_block(&mut self,i:u64,b:&mut[u8])->Result<(),DeviceError>{self.reads[i as usize]+=1;self.disk.read_block(i,b)}
        fn write_block(&mut self,i:u64,b:&[u8])->Result<(),DeviceError>{self.disk.write_block(i,b)}
        fn flush(&mut self)->Result<(),DeviceError>{self.disk.flush()}
    }
    #[test]fn normal_load_reads_only_newest_payload_once(){
        let mut disk=[0u8;512];
        {
            let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut disk,64).unwrap(),0,4).unwrap();
            s.commit(&[1;100]).unwrap();s.commit(&[2;100]).unwrap();
        }
        let mut s=Snapshot::<_,64>::new(Counted{disk:RamDisk::new(&mut disk,64).unwrap(),reads:[0;8]},0,4).unwrap();
        let mut out=[0;100];assert_eq!(s.load(&mut out),Ok(Some(100)));assert_eq!(out,[2;100]);
        assert_eq!(s.into_device().reads,[1,0,0,0,1,1,1,0]);
        disk[5*64]^=1;
        let mut s=Snapshot::<_,64>::new(Counted{disk:RamDisk::new(&mut disk,64).unwrap(),reads:[0;8]},0,4).unwrap();
        assert_eq!(s.load(&mut out),Ok(Some(100)));assert_eq!(out,[1;100]);
        assert_eq!(s.into_device().reads,[1,1,1,0,1,1,1,0]);
    }
    #[test]fn equal_generations_and_small_buffer_are_checked(){
        let mut disk=[0u8;512];
        {
            let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut disk,64).unwrap(),0,4).unwrap();
            s.commit(b"old").unwrap();s.commit(&[2;100]).unwrap();
        }
        // Newer corrupt payload must not hide a valid shorter snapshot.
        disk[5*64]^=1;
        let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut disk,64).unwrap(),0,4).unwrap();
        let mut out=[0;3];assert_eq!(s.load(&mut out),Ok(Some(3)));assert_eq!(&out,b"old");
        let _=s.into_device();
        disk[5*64]^=1;
        let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut disk,64).unwrap(),0,4).unwrap();
        assert_eq!(s.load(&mut out),Err(Error::BufferTooSmall));
        let _=s.into_device();
        disk[4*64+8..4*64+16].copy_from_slice(&1u64.to_le_bytes());
        let check=crc(&disk[4*64..4*64+28]);disk[4*64+28..4*64+32].copy_from_slice(&check.to_le_bytes());
        let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut disk,64).unwrap(),0,4).unwrap();
        assert_eq!(s.load(&mut[0;100]),Err(Error::Corrupt));
        assert_eq!(s.commit(b"x"),Err(Error::Corrupt));
    }
    #[test]fn write_denial_during_preflight_scan_does_not_arm_recovery(){
        struct Policy<'a>{disk:RamDisk<'a>,allowed:bool,revoke:bool,writes:usize,flushes:usize}
        impl heimdall_hal::Device for Policy<'_>{
            fn name(&self)->&str{"scan policy"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for Policy<'_>{
            fn block_size(&self)->usize{self.disk.block_size()}
            fn block_count(&self)->u64{self.disk.block_count()}
            fn check_write_access(&self)->Result<(),DeviceError>{
                if self.allowed{Ok(())}else{Err(DeviceError::Unsupported)}
            }
            fn read_block(&mut self,i:u64,out:&mut[u8])->Result<(),DeviceError>{
                self.disk.read_block(i,out)?;
                if self.revoke{self.allowed=false;}
                Ok(())
            }
            fn write_block(&mut self,i:u64,data:&[u8])->Result<(),DeviceError>{
                self.writes+=1;self.disk.write_block(i,data)
            }
            fn flush(&mut self)->Result<(),DeviceError>{self.flushes+=1;Ok(())}
        }
        let mut bytes=[0;512];
        let mut s=Snapshot::<_,64>::new(Policy{disk:RamDisk::new(&mut bytes,64).unwrap(),allowed:true,revoke:false,writes:0,flushes:0},0,4).unwrap();
        s.commit(b"old").unwrap();
        let before=(s.device.writes,s.device.flushes);
        s.device.revoke=true;
        assert_eq!(s.commit(b"new"),Err(Error::Device(DeviceError::Unsupported)));
        assert_eq!((s.device.writes,s.device.flushes),before);
        assert!(!s.recovery_required());assert!(!s.invalidated());
        let mut out=[0;3];assert_eq!(s.load(&mut out),Ok(Some(3)));assert_eq!(&out,b"old");
        s.device.revoke=false;s.device.allowed=true;
        assert_eq!(s.commit(b"new"),Ok(2));
        assert_eq!(s.load(&mut out),Ok(Some(3)));assert_eq!(&out,b"new");
    }
    #[test]fn versioned_commit_rejects_stale_revision_after_fallback(){
        let mut disk=[0u8;512];
        let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut disk,64).unwrap(),0,4).unwrap();
        let mut out=[0;8];
        let (len,blank)=s.load_versioned(&mut out).unwrap();
        assert_eq!(len,None);assert_eq!(blank.generation(),None);
        let old=s.commit_if(blank,b"old").unwrap();
        assert_eq!(old.generation(),Some(1));
        assert_eq!(s.commit_if(blank,b"stale"),Err(Error::Conflict));
        let new=s.commit_if(old,b"new").unwrap();
        assert_eq!(new.generation(),Some(2));
        // Simulate corruption of the latest payload after successful load.
        s.device.write_block(5,&[0;64]).unwrap();
        assert_eq!(s.commit_if(new,b"not published"),Err(Error::Conflict));
        assert!(!s.recovery_required());assert!(!s.invalidated());
        assert_eq!(s.load_versioned(&mut out),Ok((Some(3),old)));
        assert_eq!(&out[..3],b"old");
        assert_eq!(s.commit_if(old,b"recovered").unwrap().generation(),Some(2));
    }
    #[test]fn final_generation_refuses_publication_without_retiring_reads(){
        let mut disk=[0u8;512];
        Snapshot::<_,64>::new(RamDisk::new(&mut disk,64).unwrap(),0,4).unwrap().commit(b"last").unwrap();
        disk[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
        let sum=crc(&disk[..28]);disk[28..32].copy_from_slice(&sum.to_le_bytes());
        let before=disk;
        {
            let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut disk,64).unwrap(),0,4).unwrap();
            for _ in 0..2{
                assert_eq!(s.commit(b"never"),Err(Error::GenerationExhausted));
                assert!(!s.recovery_required());assert!(!s.invalidated());
                let mut out=[0;4];assert_eq!(s.load(&mut out),Ok(Some(4)));assert_eq!(&out,b"last");
            }
        }
        assert_eq!(disk,before);
    }
    #[test]fn reopen_and_corrupt_newest(){
        let mut disk=[0u8;512];let mut out=[0u8;100];
        {
            let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut disk,64).unwrap(),0,4).unwrap();
            assert_eq!(s.load(&mut out),Ok(None));assert_eq!(s.commit(b"old"),Ok(1));assert_eq!(s.commit(&[7;100]),Ok(2));
            assert_eq!(s.load(&mut out),Ok(Some(100)));assert_eq!(out,[7;100]);
        }
        disk[5*64]^=1;
        let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut disk,64).unwrap(),0,4).unwrap();
        assert_eq!(s.load(&mut out),Ok(Some(3)));assert_eq!(&out[..3],b"old");
    }
    struct Fault<'a>{disk:RamDisk<'a>,left:usize}
    impl heimdall_hal::Device for Fault<'_>{
        fn name(&self)->&str{"fault"}
        fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
    }
    impl BlockDevice for Fault<'_>{
        fn block_size(&self)->usize{self.disk.block_size()}
        fn block_count(&self)->u64{self.disk.block_count()}
        fn read_block(&mut self,i:u64,b:&mut[u8])->Result<(),DeviceError>{self.disk.read_block(i,b)}
        fn write_block(&mut self,i:u64,b:&[u8])->Result<(),DeviceError>{
            if self.left==0{return Err(DeviceError::Io);}self.left-=1;self.disk.write_block(i,b)
        }
        fn flush(&mut self)->Result<(),DeviceError>{if self.left==0{return Err(DeviceError::Io);}self.left-=1;Ok(())}
    }
    #[test]fn ambiguous_publication_requires_recovery_before_any_further_io(){
        let mut original=[0u8;512];
        Snapshot::<_,64>::new(RamDisk::new(&mut original,64).unwrap(),0,4).unwrap().commit(b"old").unwrap();
        for left in 0..7{
            let mut bytes=original;
            let dev=Fault{disk:RamDisk::new(&mut bytes,64).unwrap(),left};
            let mut s=Snapshot::<_,64>::new(dev,0,4).unwrap();
            assert!(!s.recovery_required());
            assert_eq!(s.commit(&[0;193]),Err(Error::TooLarge));
            assert!(!s.recovery_required());
            assert_eq!(s.commit(&[9;100]),Err(Error::Device(DeviceError::Io)));
            assert!(s.recovery_required());
            // Make the transport usable again. The existing snapshot must
            // still reject both reads and writes until explicit reopening.
            s.device.left=100;
            let mut out=[0x55;100];
            assert_eq!(s.load(&mut out),Err(Error::Device(DeviceError::NotReady)));
            assert_eq!(out,[0x55;100]);
            assert_eq!(s.commit(b"unexpected"),Err(Error::Device(DeviceError::NotReady)));
            assert_eq!(s.device.left,100);
            let mut fresh=Snapshot::<_,64>::new(s.into_device(),0,4).unwrap();
            let n=fresh.load(&mut out).unwrap().unwrap();
            assert!((n==3&&&out[..3]==b"old")||(n==100&&out==[9;100]));
            assert!(fresh.commit(b"recovered").is_ok());
            assert!(!fresh.recovery_required());
        }
    }
    #[test]fn failure_at_each_publish_step_preserves_a_snapshot(){
        let mut original=[0u8;512];
        Snapshot::<_,64>::new(RamDisk::new(&mut original,64).unwrap(),0,4).unwrap().commit(b"old").unwrap();
        for left in 0..=7{
            let mut bytes=original;let mut out=[0u8;100];
            {
                let dev=Fault{disk:RamDisk::new(&mut bytes,64).unwrap(),left};
                let mut s=Snapshot::<_,64>::new(dev,0,4).unwrap();let _=s.commit(&[9;100]);
            }
            let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut bytes,64).unwrap(),0,4).unwrap();
            let n=s.load(&mut out).unwrap().unwrap();
            assert!((n==3&&&out[..3]==b"old")||(n==100&&out==[9;100]));
        }
    }
    // Separate volatile and durable media. Successful flush publishes all
    // prior writes; a failed write or flush may persist only a prefix.
    struct CrashDisk{
        durable:[u8;512],volatile:[u8;512],remaining:usize,tear:usize,
    }
    impl CrashDisk{
        fn new(bytes:[u8;512],remaining:usize,tear:usize)->Self{
            Self{durable:bytes,volatile:bytes,remaining,tear}
        }
        fn cut(&mut self)->bool{
            if self.remaining==0{return true;}
            self.remaining-=1;false
        }
    }
    impl heimdall_hal::Device for CrashDisk{
        fn name(&self)->&str{"crash-disk"}
        fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
    }
    impl BlockDevice for CrashDisk{
        fn block_size(&self)->usize{64}
        fn block_count(&self)->u64{8}
        fn read_block(&mut self,index:u64,out:&mut[u8])->Result<(),DeviceError>{
            let start=index as usize*64;out.copy_from_slice(&self.volatile[start..start+64]);Ok(())
        }
        fn write_block(&mut self,index:u64,input:&[u8])->Result<(),DeviceError>{
            let start=index as usize*64;
            if self.cut(){
                let n=self.tear.min(64);
                self.durable[start..start+n].copy_from_slice(&input[..n]);
                return Err(DeviceError::Io);
            }
            self.volatile[start..start+64].copy_from_slice(input);Ok(())
        }
        fn flush(&mut self)->Result<(),DeviceError>{
            if self.cut(){
                let n=self.tear.min(512);
                self.durable[..n].copy_from_slice(&self.volatile[..n]);
                return Err(DeviceError::Io);
            }
            self.durable=self.volatile;Ok(())
        }
    }
    #[test]fn crash_recovery_under_torn_writes_and_partial_flushes(){
        for old_generation in [1,2]{
            let mut initial=[0u8;512];
            {
                let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut initial,64).unwrap(),0,4).unwrap();
                for _ in 0..old_generation{s.commit(b"old").unwrap();}
            }
            for cut in 0..=7{
                for tear in [0,1,7,16,24,28,31,32,63,64,127,255,256,511,512]{
                    let mut s=Snapshot::<_,64>::new(CrashDisk::new(initial,cut,tear),0,4).unwrap();
                    let publication=s.commit(&[9;100]);
                    let mut disk=s.into_device().durable;
                    let mut reboot=Snapshot::<_,64>::new(RamDisk::new(&mut disk,64).unwrap(),0,4).unwrap();
                    let mut out=[0u8;100];
                    let n=reboot.load(&mut out).unwrap().unwrap();
                    assert!((n==3&&&out[..3]==b"old")||(n==100&&out==[9;100]),
                        "generation {old_generation} cut {cut} tear {tear}");
                    if publication.is_ok(){assert_eq!(n,100);}
                }
            }
        }
    }
    #[test]fn geometry_changes_stop_snapshot_scan_and_publication(){
        struct Changing{size:usize,count:u64,calls:usize,change_at:usize,change_size:bool}
        impl heimdall_hal::Device for Changing{
            fn name(&self)->&str{"changing"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl Changing{
            fn tick(&mut self){
                self.calls+=1;
                if self.calls==self.change_at{
                    if self.change_size{self.size*=2;}else{self.count+=1;}
                }
            }
        }
        impl BlockDevice for Changing{
            fn block_size(&self)->usize{self.size}
            fn block_count(&self)->u64{self.count}
            fn read_block(&mut self,_:u64,out:&mut[u8])->Result<(),DeviceError>{out.fill(0);self.tick();Ok(())}
            fn write_block(&mut self,_:u64,_:&[u8])->Result<(),DeviceError>{self.tick();Ok(())}
            fn flush(&mut self)->Result<(),DeviceError>{self.tick();Ok(())}
        }
        // Two blank-header reads, then six publication callbacks for a
        // one-block payload. A change at any callback stops the sequence.
        for change_size in [false,true]{
            for change_at in 1..=8{
                let dev=Changing{size:64,count:8,calls:0,change_at,change_size};
                let mut s=Snapshot::<_,64>::new(dev,0,4).unwrap();
                assert_eq!(s.commit(b"x"),Err(Error::Device(DeviceError::NotReady)));
                assert_eq!(s.recovery_required(),change_at>2);
                assert_eq!(s.device.calls,change_at);
                assert!(s.invalidated());
                // Returning to the original geometry is not recovery.
                s.device.size=64;s.device.count=8;
                assert_eq!(s.load(&mut[0;1]),Err(Error::Device(DeviceError::NotReady)));
                assert_eq!(s.device.calls,change_at);
            }
        }
    }
    #[test]fn read_failure_preserves_first_error_and_retires_only_invalid_bindings(){
        struct Changing{count:u64,reads:usize,change:bool,fail:bool}
        impl heimdall_hal::Device for Changing{
            fn name(&self)->&str{"changing"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for Changing{
            fn block_size(&self)->usize{64}
            fn block_count(&self)->u64{self.count}
            fn read_block(&mut self,_:u64,out:&mut[u8])->Result<(),DeviceError>{
                self.reads+=1;
                if self.change{self.count=9;}
                if self.fail{return Err(DeviceError::Io);}
                out.fill(0);Ok(())
            }
            fn write_block(&mut self,_:u64,_:&[u8])->Result<(),DeviceError>{Ok(())}
            fn flush(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        for change in [false,true]{
            let mut s=Snapshot::<_,64>::new(Changing{count:8,reads:0,change,fail:true},0,4).unwrap();
            assert_eq!(s.load(&mut[0;1]),Err(Error::Device(DeviceError::Io)));
            assert_eq!(s.invalidated(),change);
            assert!(!s.recovery_required());
            s.device.count=8;s.device.change=false;s.device.fail=false;
            if change{
                assert_eq!(s.check_ready(),Err(Error::Device(DeviceError::NotReady)));
                assert_eq!(s.load(&mut[0;1]),Err(Error::Device(DeviceError::NotReady)));
                assert_eq!(s.device.reads,1);
                let mut fresh=Snapshot::<_,64>::new(s.into_device(),0,4).unwrap();
                assert_eq!(fresh.load(&mut[0;1]),Ok(None));
            }else{
                assert_eq!(s.load(&mut[0;1]),Ok(None));
                assert_eq!(s.device.reads,3);
            }
        }
    }
    #[test]fn caught_read_unwind_retires_snapshot_without_marking_publication(){
        extern crate std;
        use std::panic::{catch_unwind,AssertUnwindSafe};
        struct Panics{reads:usize}
        impl heimdall_hal::Device for Panics{
            fn name(&self)->&str{"panic-read"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for Panics{
            fn block_size(&self)->usize{64}
            fn block_count(&self)->u64{8}
            fn read_block(&mut self,_:u64,out:&mut[u8])->Result<(),DeviceError>{
                self.reads+=1;
                if self.reads==1{panic!("injected read unwind");}
                out.fill(0);Ok(())
            }
            fn write_block(&mut self,_:u64,_:&[u8])->Result<(),DeviceError>{Ok(())}
            fn flush(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        let mut s=Snapshot::<_,64>::new(Panics{reads:0},0,4).unwrap();
        assert!(catch_unwind(AssertUnwindSafe(||s.load(&mut[0;1]))).is_err());
        assert!(s.invalidated());assert!(!s.recovery_required());
        assert_eq!(s.load(&mut[0;1]),Err(Error::Device(DeviceError::NotReady)));
        assert_eq!(s.commit(b"x"),Err(Error::Device(DeviceError::NotReady)));
        let disk=s.into_device();assert_eq!(disk.reads,1);
        let mut fresh=Snapshot::<_,64>::new(disk,0,4).unwrap();
        assert_eq!(fresh.load(&mut[0;1]),Ok(None));
    }
    #[test]fn corrupt_media_not_overwritten(){
        let mut bytes=[0u8;256];bytes[0]=1;
        let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut bytes,64).unwrap(),0,2).unwrap();
        assert_eq!(s.commit(b"x"),Err(Error::Corrupt));assert_eq!(bytes[0],1);
    }
}
