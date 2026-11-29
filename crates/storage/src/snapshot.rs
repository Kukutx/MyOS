//! Two-bank checksummed snapshots on an exclusively owned block device.
//! A commit invalidates the inactive header, writes payload, flushes, then
//! publishes the new header and flushes again. Requires ordered durable flushes.
use heimdallos_hal::{BlockDevice,DeviceError};
const MAGIC:&[u8;8]=b"VYRASNP1";
const HEADER:usize=32;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Geometry,TooLarge,BufferTooSmall,Corrupt,GenerationExhausted,Device(DeviceError)}
impl From<DeviceError> for Error{fn from(e:DeviceError)->Self{Self::Device(e)}}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct Header{generation:u64,length:usize,crc:u32}
#[derive(Clone,Copy)]
enum Bank{Blank,Invalid,Valid(Header)}
fn crc_step(mut crc:u32,bytes:&[u8])->u32{
    for &b in bytes{
        crc^=u32::from(b);
        for _ in 0..8{crc=(crc>>1)^(0xedb88320 & 0u32.wrapping_sub(crc&1));}
    }crc
}
fn crc(bytes:&[u8])->u32{!crc_step(u32::MAX,bytes)}
pub struct Snapshot<D,const B:usize>{device:D,start:u64,bank_blocks:u64,capacity:usize}
impl<D:BlockDevice,const B:usize> Snapshot<D,B>{
    pub fn new(device:D,start:u64,bank_blocks:u64)->Result<Self,Error>{
        if !(HEADER..=4096).contains(&B)||device.block_size()!=B||bank_blocks<2{return Err(Error::Geometry);}
        let end=bank_blocks.checked_mul(2).and_then(|n|start.checked_add(n)).ok_or(Error::Geometry)?;
        let capacity=usize::try_from(bank_blocks-1).ok().and_then(|n|n.checked_mul(B)).filter(|n|*n<=16*1024*1024).ok_or(Error::Geometry)?;
        if end>device.block_count(){return Err(Error::Geometry);}
        Ok(Self{device,start,bank_blocks,capacity})
    }
    pub fn capacity(&self)->usize{self.capacity}
    pub fn into_device(self)->D{self.device}
    fn base(&self,bank:usize)->u64{self.start+bank as u64*self.bank_blocks}
    fn inspect(&mut self,bank:usize)->Result<Bank,Error>{
        let base=self.base(bank);let mut buf=[0u8;B];
        self.device.read_block(base,&mut buf)?;
        if buf.iter().all(|b|*b==0){return Ok(Bank::Blank);}
        if &buf[..8]!=MAGIC||crc(&buf[..28])!=u32::from_le_bytes(buf[28..32].try_into().unwrap()){return Ok(Bank::Invalid);}
        let generation=u64::from_le_bytes(buf[8..16].try_into().unwrap());
        let Some(length)=usize::try_from(u64::from_le_bytes(buf[16..24].try_into().unwrap())).ok().filter(|n|*n<=self.capacity)else{return Ok(Bank::Invalid);};
        let expected=u32::from_le_bytes(buf[24..28].try_into().unwrap());
        if generation==0{return Ok(Bank::Invalid);}
        let mut left=length;let mut index=1;let mut check=u32::MAX;
        while left!=0{
            self.device.read_block(base+index,&mut buf)?;
            let n=left.min(B);check=crc_step(check,&buf[..n]);left-=n;index+=1;
        }
        if !check!=expected{return Ok(Bank::Invalid);}
        Ok(Bank::Valid(Header{generation,length,crc:expected}))
    }
    fn latest(&mut self)->Result<Option<(usize,Header)>,Error>{
        let a=self.inspect(0)?;let b=self.inspect(1)?;
        match(a,b){
            (Bank::Valid(a),Bank::Valid(b))=>{
                if a.generation==b.generation{return Err(Error::Corrupt);}
                if a.generation>b.generation{Ok(Some((0,a)))}else{Ok(Some((1,b)))}
            }
            (Bank::Valid(a),_)=>Ok(Some((0,a))),
            (_,Bank::Valid(b))=>Ok(Some((1,b))),
            (Bank::Blank,Bank::Blank)=>Ok(None),
            _=>Err(Error::Corrupt),
        }
    }
    /// None means both headers are blank. Invalid nonblank media is not formatted implicitly.
    pub fn load(&mut self,out:&mut[u8])->Result<Option<usize>,Error>{
        let Some((bank,h))=self.latest()?else{return Ok(None);};
        if out.len()<h.length{return Err(Error::BufferTooSmall);}
        let base=self.base(bank);let mut buf=[0u8;B];let mut done=0;let mut index=1;
        while done<h.length{
            self.device.read_block(base+index,&mut buf)?;
            let n=(h.length-done).min(B);out[done..done+n].copy_from_slice(&buf[..n]);done+=n;index+=1;
        }
        if crc(&out[..h.length])!=h.crc{return Err(Error::Corrupt);}
        Ok(Some(h.length))
    }
    /// If this returns a device error, publication may be ambiguous. Reopen
    /// and inspect before attempting further application-level mutations.
    pub fn commit(&mut self,data:&[u8])->Result<u64,Error>{
        if data.len()>self.capacity{return Err(Error::TooLarge);}
        let (bank,generation)=match self.latest()?{None=>(0,1),Some((b,h))=>(1-b,h.generation.checked_add(1).ok_or(Error::GenerationExhausted)?)};
        let base=self.base(bank);let mut buf=[0u8;B];
        self.device.write_block(base,&buf)?;self.device.flush()?;
        for (i,chunk) in data.chunks(B).enumerate(){
            buf.fill(0);buf[..chunk.len()].copy_from_slice(chunk);
            self.device.write_block(base+1+i as u64,&buf)?;
        }
        self.device.flush()?;
        buf.fill(0);buf[..8].copy_from_slice(MAGIC);buf[8..16].copy_from_slice(&generation.to_le_bytes());
        buf[16..24].copy_from_slice(&(data.len() as u64).to_le_bytes());buf[24..28].copy_from_slice(&crc(data).to_le_bytes());
        let header_crc=crc(&buf[..28]);buf[28..32].copy_from_slice(&header_crc.to_le_bytes());
        self.device.write_block(base,&buf)?;self.device.flush()?;Ok(generation)
    }
}
#[cfg(test)]
mod tests{
    use super::*;use crate::RamDisk;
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
    impl heimdallos_hal::Device for Fault<'_>{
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
    #[test]fn corrupt_media_not_overwritten(){
        let mut bytes=[0u8;256];bytes[0]=1;
        let mut s=Snapshot::<_,64>::new(RamDisk::new(&mut bytes,64).unwrap(),0,2).unwrap();
        assert_eq!(s.commit(b"x"),Err(Error::Corrupt));assert_eq!(bytes[0],1);
    }
}
