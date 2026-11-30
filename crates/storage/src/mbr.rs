//! Read-only legacy MBR primary-partition discovery.
//! Protective GPT and extended-partition tables require separate parsers.
use heimdall_hal::{BlockDevice,DeviceError};
use crate::volume::{Access,Volume};

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Device(DeviceError),Invalid,Overlap,Unsupported,Missing}
impl From<DeviceError> for Error{fn from(e:DeviceError)->Self{Self::Device(e)}}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Partition{kind:u8,bootable:bool,start:u64,blocks:u64}
impl Partition{
    pub fn kind(self)->u8{self.kind}
    pub fn bootable(self)->bool{self.bootable}
    pub fn start(self)->u64{self.start}
    pub fn blocks(self)->u64{self.blocks}
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Table{entries:[Option<Partition>;4],disk_blocks:u64,block_size:usize}
impl Table{
    /// Read LBA zero into caller-owned scratch. Only the first 512 bytes
    /// contain the MBR; LBAs use the backing logical block size.
    pub fn read<D:BlockDevice+?Sized>(device:&mut D,scratch:&mut[u8])->Result<Self,Error>{
        let size=device.block_size();let count=device.block_count();
        if size<512||count==0{return Err(Error::Unsupported);}
        if scratch.len()!=size{return Err(Error::Device(DeviceError::BufferTooSmall));}
        device.read_block(0,scratch)?;
        Self::parse(scratch,count)
    }
    /// Validate a complete logical sector, preserving original slot order.
    /// No CHS interpretation: only the explicit LBA extents are trusted.
    pub fn parse(sector:&[u8],disk_blocks:u64)->Result<Self,Error>{
        if sector.len()<512||disk_blocks==0{return Err(Error::Unsupported);}
        if sector[510..512]!=[0x55,0xaa]{return Err(Error::Invalid);}
        let mut entries:[Option<Partition>;4]=[None;4];
        for (i,record) in sector[446..510].chunks_exact(16).enumerate(){
            let bootable=match record[0]{0=>false,0x80=>true,_=>return Err(Error::Invalid)};
            let kind=record[4];
            let start=u64::from(u32::from_le_bytes(record[8..12].try_into().map_err(|_|Error::Invalid)?));
            let blocks=u64::from(u32::from_le_bytes(record[12..16].try_into().map_err(|_|Error::Invalid)?));
            if kind==0{
                if bootable||start!=0||blocks!=0{return Err(Error::Invalid);}
                continue;
            }
            if matches!(kind,0x05|0x0f|0x85|0xee){return Err(Error::Unsupported);}
            // LBA zero belongs to the table. Reject an extent outside
            // both the disk and the legacy 32-bit LBA address space.
            let end=start.checked_add(blocks).ok_or(Error::Invalid)?;
            if start==0||blocks==0||end>disk_blocks||end>1u64<<32{return Err(Error::Invalid);}
            if entries.iter().flatten().any(|p|start<p.start+p.blocks&&p.start<end){return Err(Error::Overlap);}
            entries[i]=Some(Partition{kind,bootable,start,blocks});
        }
        Ok(Self{entries,disk_blocks,block_size:sector.len()})
    }
    pub fn entries(&self)->&[Option<Partition>;4]{&self.entries}
    /// Turn one validated primary partition into a bounded volume. Geometry
    /// must match the parsed device; matching geometry is not media identity.
    /// The caller still owns the access-policy decision.
    pub fn open<D:BlockDevice>(&self,device:D,slot:usize,access:Access)->Result<Volume<D>,Error>{
        let entry=self.entries.get(slot).copied().flatten().ok_or(Error::Missing)?;
        if device.block_size()!=self.block_size||device.block_count()!=self.disk_blocks{
            return Err(Error::Device(DeviceError::NotReady));
        }
        Ok(Volume::new(device,entry.start,entry.blocks,access)?)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::{RamDisk,snapshot::Snapshot};
    fn blank()->[u8;512]{let mut b=[0;512];b[510..].copy_from_slice(&[0x55,0xaa]);b}
    fn entry(b:&mut[u8],slot:usize,kind:u8,boot:u8,start:u32,count:u32){
        let at=446+16*slot;b[at]=boot;b[at+4]=kind;
        b[at+8..at+12].copy_from_slice(&start.to_le_bytes());
        b[at+12..at+16].copy_from_slice(&count.to_le_bytes());
    }
    #[test]fn parsed_volume_preserves_table_and_neighboring_sectors(){
        let mut bytes=[0u8;12*512];let mut table=blank();
        entry(&mut table,1,0x83,0x80,1,8);entry(&mut table,3,0x07,0,9,3);
        bytes[..512].copy_from_slice(&table);bytes[9*512..].fill(0xa5);
        let mut disk=RamDisk::new(&mut bytes,512).unwrap();let mut scratch=[0;512];
        let partitions=Table::read(&mut disk,&mut scratch).unwrap();
        assert_eq!(partitions.entries()[0],None);
        let p=partitions.entries()[1].unwrap();
        assert_eq!((p.kind(),p.bootable(),p.start(),p.blocks()),(0x83,true,1,8));
        let volume=partitions.open(disk,1,Access::ReadWrite).unwrap();
        let mut snapshot=Snapshot::<_,512>::new(volume,0,4).unwrap();
        snapshot.commit(b"test").unwrap();
        assert_eq!(snapshot.load(&mut scratch),Ok(Some(4)));
        assert_eq!(&scratch[..4],b"test");
        let mut disk=snapshot.into_device().into_device();
        disk.read_block(0,&mut scratch).unwrap();assert_eq!(scratch,table);
        for i in 9..12{disk.read_block(i,&mut scratch).unwrap();assert_eq!(scratch,[0xa5;512]);}
        let mut ro=partitions.open(disk,3,Access::ReadOnly).unwrap();
        assert_eq!(ro.write_block(0,&[0;512]),Err(DeviceError::Unsupported));
    }
    #[test]fn malformed_or_unsupported_tables_fail_without_partial_results(){
        assert_eq!(Table::parse(&[0;512],100),Err(Error::Invalid));
        assert_eq!(Table::parse(&[0;511],100),Err(Error::Unsupported));
        let mut b=blank();entry(&mut b,0,0x83,0,1,5);
        entry(&mut b,1,0x83,0,5,1);assert_eq!(Table::parse(&b,100),Err(Error::Overlap));
        entry(&mut b,1,0x83,0,6,1);assert!(Table::parse(&b,100).is_ok());
        for kind in [0x05,0x0f,0x85,0xee]{
            entry(&mut b,1,kind,0,6,1);assert_eq!(Table::parse(&b,100),Err(Error::Unsupported));
        }
        for (kind,boot,start,count) in [(0,0,1,0),(0,0x80,0,0),(0x83,1,6,1),(0x83,0,0,1),(0x83,0,6,0),(0x83,0,99,2)]{
            entry(&mut b,1,kind,boot,start,count);assert_eq!(Table::parse(&b,100),Err(Error::Invalid));
        }
        entry(&mut b,1,0x83,0,u32::MAX,2);
        assert_eq!(Table::parse(&b,u64::MAX),Err(Error::Invalid));
        entry(&mut b,1,0x83,0,u32::MAX,1);
        assert!(Table::parse(&b,1u64<<32).is_ok());
    }
    #[test]fn opening_checks_original_geometry_and_validated_slot(){
        let mut b=blank();entry(&mut b,0,0x83,0,1,1);
        let t=Table::parse(&b,2).unwrap();
        let mut bytes=[0;1024];
        assert!(matches!(t.open(RamDisk::new(&mut bytes,512).unwrap(),4,Access::ReadOnly),Err(Error::Missing)));
        assert!(matches!(t.open(RamDisk::new(&mut bytes,256).unwrap(),0,Access::ReadOnly),Err(Error::Device(DeviceError::NotReady))));
    }
}
