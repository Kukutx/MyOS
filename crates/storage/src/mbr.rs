//! Read-only legacy MBR primary-partition discovery.
//! ExtendedTable explicitly follows bounded EBR chains; protective GPT is separate.
use heimdall_hal::{BlockDevice,DeviceError};
use crate::{Geometry,volume::{Access,Volume}};

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Device(DeviceError),Invalid,Overlap,Unsupported,Missing,Capacity,Cycle}
impl From<DeviceError> for Error{fn from(e:DeviceError)->Self{Self::Device(e)}}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Partition{kind:u8,bootable:bool,start:u64,blocks:u64}
impl Partition{
    pub fn kind(self)->u8{self.kind}
    pub fn bootable(self)->bool{self.bootable}
    pub fn start(self)->u64{self.start}
    pub fn blocks(self)->u64{self.blocks}
}
fn extended(kind:u8)->bool{matches!(kind,0x05|0x0f|0x85)}
fn record(r:&[u8])->Result<Option<Partition>,Error>{
    let bootable=match r[0]{0=>false,0x80=>true,_=>return Err(Error::Invalid)};
    let kind=r[4];
    let start=u64::from(u32::from_le_bytes(r[8..12].try_into().map_err(|_|Error::Invalid)?));
    let blocks=u64::from(u32::from_le_bytes(r[12..16].try_into().map_err(|_|Error::Invalid)?));
    if kind==0{
        if bootable||start!=0||blocks!=0{return Err(Error::Invalid);}
        return Ok(None);
    }
    if kind==0xee{return Err(Error::Unsupported);}
    if start==0||blocks==0{return Err(Error::Invalid);}
    Ok(Some(Partition{kind,bootable,start,blocks}))
}
fn overlap(a:Partition,b:Partition)->bool{a.start<b.start+b.blocks&&b.start<a.start+a.blocks}
fn primary(sector:&[u8],disk_blocks:u64,allow_extended:bool)->Result<[Option<Partition>;4],Error>{
    if sector.len()<512||disk_blocks==0{return Err(Error::Unsupported);}
    if sector[510..512]!=[0x55,0xaa]{return Err(Error::Invalid);}
    let mut entries:[Option<Partition>;4]=[None;4];
    for (i,r) in sector[446..510].chunks_exact(16).enumerate(){
        let Some(p)=record(r)?else{continue;};
        if extended(p.kind)&&!allow_extended{return Err(Error::Unsupported);}
        let end=p.start.checked_add(p.blocks).ok_or(Error::Invalid)?;
        if end>disk_blocks||end>1u64<<32{return Err(Error::Invalid);}
        if entries.iter().flatten().any(|q|overlap(p,*q)){return Err(Error::Overlap);}
        entries[i]=Some(p);
    }
    Ok(entries)
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Table{entries:[Option<Partition>;4],geometry:Geometry,bound:bool}
impl Table{
    /// Read LBA zero into caller-owned scratch. Only the first 512 bytes
    /// contain the MBR; LBAs use the backing logical block size.
    pub fn read<D:BlockDevice+?Sized>(device:&mut D,scratch:&mut[u8])->Result<Self,Error>{
        let geometry=Geometry::capture(device);
        let size=geometry.block;let count=geometry.count;
        if size<512||count==0{return Err(Error::Unsupported);}
        if scratch.len()!=size{return Err(Error::Device(DeviceError::BufferTooSmall));}
        geometry.read(device,0,scratch)?;
        let entries=primary(scratch,count,false)?;
        Ok(Self{entries,geometry,bound:true})
    }
    /// Validate a complete logical sector, preserving original slot order.
    /// No CHS interpretation: only the explicit LBA extents are trusted.
    pub fn parse(sector:&[u8],disk_blocks:u64)->Result<Self,Error>{
        let entries=primary(sector,disk_blocks,false)?;
        Ok(Self{entries,geometry:Geometry{block:sector.len(),count:disk_blocks,identity:None},bound:false})
    }
    pub fn entries(&self)->&[Option<Partition>;4]{&self.entries}
    /// Turn one validated primary partition into a bounded volume. Geometry
    /// must match the parsed device. Live discovery also checks a reported
    /// medium identity; raw-sector parsing cannot establish identity.
    /// The caller still owns the access-policy decision.
    pub fn open<D:BlockDevice>(&self,device:D,slot:usize,access:Access)->Result<Volume<D>,Error>{
        let entry=self.entries.get(slot).copied().flatten().ok_or(Error::Missing)?;
        let geometry=if self.bound{self.geometry}else{
            let captured=Geometry::capture(&device);
            if captured.block!=self.geometry.block||captured.count!=self.geometry.count{
                return Err(Error::Device(DeviceError::NotReady));
            }
            captured
        };
        Ok(Volume::new_bound(device,entry.start,entry.blocks,access,geometry)?)
    }
}
/// Bounded legacy extended-partition discovery. The container is metadata,
/// never an exposed data partition. At most one extended container is
/// supported, and EBR data/link records must occupy slots zero and one.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct ExtendedTable<const N:usize>{
    primary:[Option<Partition>;4],logical:[Option<Partition>;N],
    geometry:Geometry,
}
impl<const N:usize> ExtendedTable<N>{
    pub fn read<D:BlockDevice+?Sized>(device:&mut D,scratch:&mut[u8])->Result<Self,Error>{
        let geometry=Geometry::capture(device);let size=geometry.block;let count=geometry.count;
        if size<512||count==0||N>128{return Err(Error::Unsupported);}
        if scratch.len()!=size{return Err(Error::Device(DeviceError::BufferTooSmall));}
        geometry.read(device,0,scratch)?;
        let mut prim=primary(scratch,count,true)?;
        let mut container=None;
        for slot in &mut prim{
            if slot.is_some_and(|p|extended(p.kind)){
                if container.is_some(){return Err(Error::Unsupported);}
                container=slot.take();
            }
        }
        let mut logical:[Option<Partition>;N]=[None;N];
        if let Some(ext)=container{
            let end=ext.start+ext.blocks;
            let mut lba=ext.start;
            let mut link_end=end;
            let mut visited=[0u64;N];
            let mut used=0usize;
            loop{
                if lba<ext.start||lba>=end||lba>=link_end{return Err(Error::Invalid);}
                if visited[..used].contains(&lba){return Err(Error::Cycle);}
                if logical[..used].iter().flatten().any(|p|p.start<=lba&&lba<p.start+p.blocks){return Err(Error::Overlap);}
                if used==N{return Err(Error::Capacity);}
                geometry.read(device,lba,scratch)?;
                if scratch[510..512]!=[0x55,0xaa]{return Err(Error::Invalid);}
                let data=record(&scratch[446..462])?.ok_or(Error::Invalid)?;
                let link=record(&scratch[462..478])?;
                if record(&scratch[478..494])?.is_some()||record(&scratch[494..510])?.is_some(){return Err(Error::Unsupported);}
                if extended(data.kind){return Err(Error::Invalid);}
                let start=lba.checked_add(data.start).ok_or(Error::Invalid)?;
                let stop=start.checked_add(data.blocks).ok_or(Error::Invalid)?;
                if stop>end||stop>link_end{return Err(Error::Invalid);}
                let p=Partition{start,..data};
                if logical[..used].iter().flatten().any(|q|overlap(p,*q))||
                    visited[..used].iter().any(|&v|start<=v&&v<stop){return Err(Error::Overlap);}
                visited[used]=lba;logical[used]=Some(p);used+=1;
                let Some(next)=link else{break;};
                if !extended(next.kind)||next.bootable{return Err(Error::Invalid);}
                lba=ext.start.checked_add(next.start).ok_or(Error::Invalid)?;
                link_end=lba.checked_add(next.blocks).ok_or(Error::Invalid)?;
                if link_end>end{return Err(Error::Invalid);}
            }
        }
        geometry.check(device)?;
        Ok(Self{primary:prim,logical,geometry})
    }
    pub fn primary(&self)->&[Option<Partition>;4]{&self.primary}
    pub fn logical(&self)->impl Iterator<Item=&Partition>{self.logical.iter().flatten()}
    /// Legacy indices 0..4 select primary slots, and 4 onward select
    /// logical partitions in traversal order. The extended container
    /// cannot be opened, and every EBR sector is excluded from data extents.
    pub fn open<D:BlockDevice>(&self,device:D,index:usize,access:Access)->Result<Volume<D>,Error>{
        let p=if index<4{self.primary[index]}else{self.logical.get(index-4).copied().flatten()}.ok_or(Error::Missing)?;
        Ok(Volume::new_bound(device,p.start,p.blocks,access,self.geometry)?)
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
    fn chain()->[u8;32*512]{
        let mut bytes=[0;32*512];let mut b=blank();
        entry(&mut b,0,0x83,0,1,3);entry(&mut b,1,0x0f,0,4,24);
        bytes[..512].copy_from_slice(&b);
        let mut b=blank();entry(&mut b,0,0x83,0,1,8);entry(&mut b,1,0x0f,0,12,12);
        bytes[4*512..5*512].copy_from_slice(&b);
        let mut b=blank();entry(&mut b,0,0x07,0,1,8);
        bytes[16*512..17*512].copy_from_slice(&b);bytes
    }
    fn read_chain<const N:usize>(bytes:&mut[u8])->Result<ExtendedTable<N>,Error>{
        ExtendedTable::read(&mut RamDisk::new(bytes,512).unwrap(),&mut[0;512])
    }
    #[test]fn live_mbr_and_ebr_bind_identity_and_stop_after_replacement(){
        struct Changing<'a>{disk:RamDisk<'a>,identity:u128,reads:usize,change_at:usize}
        impl heimdall_hal::Device for Changing<'_>{
            fn name(&self)->&str{"changing"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for Changing<'_>{
            fn block_size(&self)->usize{512}
            fn block_count(&self)->u64{self.disk.block_count()}
            fn media_identity(&self)->Option<u128>{Some(self.identity)}
            fn read_block(&mut self,i:u64,out:&mut[u8])->Result<(),DeviceError>{
                self.disk.read_block(i,out)?;self.reads+=1;
                if self.reads==self.change_at{self.identity+=1;}
                Ok(())
            }
            fn write_block(&mut self,i:u64,data:&[u8])->Result<(),DeviceError>{self.disk.write_block(i,data)}
            fn flush(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        for change_at in 1..=3{
            let mut bytes=chain();
            let mut disk=Changing{disk:RamDisk::new(&mut bytes,512).unwrap(),identity:1,reads:0,change_at};
            assert_eq!(ExtendedTable::<2>::read(&mut disk,&mut[0;512]),Err(Error::Device(DeviceError::NotReady)));
            assert_eq!(disk.reads,change_at);
        }
        let mut bytes=[0u8;1024];let mut sector=blank();entry(&mut sector,0,0x83,0,1,1);
        bytes[..512].copy_from_slice(&sector);
        let mut disk=Changing{disk:RamDisk::new(&mut bytes,512).unwrap(),identity:1,reads:0,change_at:1};
        assert_eq!(Table::read(&mut disk,&mut[0;512]),Err(Error::Device(DeviceError::NotReady)));
        disk.change_at=0;
        let table=Table::read(&mut disk,&mut[0;512]).unwrap();
        disk.identity+=1;
        assert!(matches!(table.open(disk,0,Access::ReadOnly),Err(Error::Device(DeviceError::NotReady))));
    }
    #[test]fn logical_volumes_exclude_extended_container_and_all_ebr_sectors(){
        let mut bytes=chain();let original=bytes;
        assert_eq!(Table::parse(&bytes[..512],32),Err(Error::Unsupported));
        let mut disk=RamDisk::new(&mut bytes,512).unwrap();
        let table=ExtendedTable::<2>::read(&mut disk,&mut[0;512]).unwrap();
        assert_eq!(table.primary()[0].unwrap().start(),1);assert_eq!(table.primary()[1],None);
        let mut entries=table.logical();
        assert_eq!(entries.next().map(|p|(p.start(),p.blocks())),Some((5,8)));
        assert_eq!(entries.next().map(|p|(p.start(),p.blocks())),Some((17,8)));
        assert!(entries.next().is_none());
        let mut other=original;
        assert!(matches!(table.open(RamDisk::new(&mut other,512).unwrap(),1,Access::ReadWrite),Err(Error::Missing)));
        assert!(matches!(table.open(RamDisk::new(&mut other,512).unwrap(),4,Access::ReadWrite),Err(Error::Device(DeviceError::NotReady))));
        let v=table.open(disk,4,Access::ReadWrite).unwrap();
        let mut s=Snapshot::<_,512>::new(v,0,4).unwrap();s.commit(b"logical").unwrap();
        let mut disk=s.into_device().into_device();
        assert_eq!(ExtendedTable::<2>::read(&mut disk,&mut[0;512]).unwrap(),table);
        drop(disk);
        assert_eq!(&bytes[..5*512],&original[..5*512]);
        assert_eq!(&bytes[13*512..],&original[13*512..]);
    }
    #[test]fn malformed_chains_fail_closed_and_never_publish_partial_tables(){
        let mut b=chain();assert_eq!(read_chain::<1>(&mut b),Err(Error::Capacity));
        let mut b=chain();
        entry(&mut b[16*512..17*512],1,0x0f,0,12,12);
        assert_eq!(read_chain::<3>(&mut b),Err(Error::Cycle));
        let mut b=chain();
        entry(&mut b[4*512..5*512],1,0x0f,0,2,12);
        assert_eq!(read_chain::<3>(&mut b),Err(Error::Overlap));
        let mut b=chain();
        entry(&mut b[16*512..17*512],0,0x83,0,1,12);
        assert_eq!(read_chain::<3>(&mut b),Err(Error::Invalid));
        let mut b=chain();b[16*512+510]=0;
        assert_eq!(read_chain::<3>(&mut b),Err(Error::Invalid));
        let mut b=chain();
        entry(&mut b[16*512..17*512],2,0x83,0,1,1);
        assert_eq!(read_chain::<3>(&mut b),Err(Error::Unsupported));
    }
    #[test]fn opening_never_rebinds_to_geometry_sampled_after_validation(){
        use core::cell::Cell;
        struct Changing<'a>{disk:RamDisk<'a>,samples:Cell<usize>,switch:Cell<usize>,reads:usize}
        impl heimdall_hal::Device for Changing<'_>{
            fn name(&self)->&str{"changing identity"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for Changing<'_>{
            fn block_size(&self)->usize{self.disk.block_size()}
            fn block_count(&self)->u64{self.disk.block_count()}
            fn media_identity(&self)->Option<u128>{
                let n=self.samples.get();self.samples.set(n+1);
                Some(if n<self.switch.get(){10}else{11})
            }
            fn read_block(&mut self,i:u64,out:&mut[u8])->Result<(),DeviceError>{self.reads+=1;self.disk.read_block(i,out)}
            fn write_block(&mut self,i:u64,data:&[u8])->Result<(),DeviceError>{self.disk.write_block(i,data)}
            fn flush(&mut self)->Result<(),DeviceError>{self.disk.flush()}
        }
        for raw in [false,true]{
            let mut bytes=[0u8;1024];let mut sector=blank();entry(&mut sector,0,0x83,0,1,1);
            bytes[..512].copy_from_slice(&sector);
            let mut disk=Changing{disk:RamDisk::new(&mut bytes,512).unwrap(),samples:Cell::new(0),switch:Cell::new(usize::MAX),reads:0};
            let table=if raw{Table::parse(&sector,2).unwrap()}else{Table::read(&mut disk,&mut[0;512]).unwrap()};
            disk.switch.set(disk.samples.get()+1);
            // Live discovery retains the old identity even if the device
            // changes immediately after successful construction validation.
            // Raw parsing captures once and rejects the changed identity
            // during construction itself.
            let opened=table.open(disk,0,Access::ReadOnly);
            if raw{assert!(matches!(opened,Err(Error::Device(DeviceError::NotReady))));}
            else{
                let mut volume=opened.unwrap();
                let mut out=[0x55;512];
                assert_eq!(volume.read_block(0,&mut out),Err(DeviceError::NotReady));
                assert_eq!(out,[0x55;512]);assert_eq!(volume.into_device().reads,1);
            }
        }
    }
    #[test]fn live_primary_table_cannot_cross_ram_disk_instances(){
        let mut bytes=[0u8;1024];let mut sector=blank();entry(&mut sector,0,0x83,0,1,1);
        bytes[..512].copy_from_slice(&sector);
        let mut other=bytes;
        let mut disk=RamDisk::new(&mut bytes,512).unwrap();
        let table=Table::read(&mut disk,&mut[0;512]).unwrap();
        let id=disk.media_identity();
        assert!(id.is_some());heimdall_hal::Device::initialize(&mut disk).unwrap();assert_eq!(disk.media_identity(),id);
        assert!(matches!(table.open(RamDisk::new(&mut other,512).unwrap(),0,Access::ReadWrite),Err(Error::Device(DeviceError::NotReady))));
        let disk=table.open(disk,0,Access::ReadOnly).unwrap().into_device();
        drop(disk);
        // Raw sector parsing intentionally has no live instance binding.
        let raw=Table::parse(&sector,2).unwrap();
        assert!(raw.open(RamDisk::new(&mut other,512).unwrap(),0,Access::ReadOnly).is_ok());
    }
    #[test]fn live_partition_table_cannot_cross_equal_sized_volume_views(){
        let mut bytes=[0u8;16*512];let mut sector=blank();
        entry(&mut sector,0,0x83,0,1,2);
        bytes[..512].copy_from_slice(&sector);
        let disk=RamDisk::new(&mut bytes,512).unwrap();
        let mut first=Volume::new(disk,0,8,Access::ReadWrite).unwrap();
        let identity=first.media_identity();
        let table=Table::read(&mut first,&mut[0;512]).unwrap();
        let partition=table.open(first,0,Access::ReadOnly).unwrap();
        let first=partition.into_device();
        assert_eq!(first.media_identity(),identity);
        let second=Volume::new(first.into_device(),8,8,Access::ReadWrite).unwrap();
        assert_ne!(second.media_identity(),identity);
        assert!(matches!(table.open(second,0,Access::ReadWrite),Err(Error::Device(DeviceError::NotReady))));
    }
    #[test]fn opening_checks_original_geometry_and_validated_slot(){
        let mut b=blank();entry(&mut b,0,0x83,0,1,1);
        let t=Table::parse(&b,2).unwrap();
        let mut bytes=[0;1024];
        assert!(matches!(t.open(RamDisk::new(&mut bytes,512).unwrap(),4,Access::ReadOnly),Err(Error::Missing)));
        assert!(matches!(t.open(RamDisk::new(&mut bytes,256).unwrap(),0,Access::ReadOnly),Err(Error::Device(DeviceError::NotReady))));
    }
}
