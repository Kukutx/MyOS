//! Bounded logical block-device view over an exclusively owned device.
//! No partition-table interpretation or implicit media discovery.
use heimdall_hal::{BlockDevice,Device,DeviceError};
use crate::Geometry;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Access{ReadOnly,ReadWrite}
pub struct Volume<D>{device:D,start:u64,blocks:u64,geometry:Geometry,access:Access}
impl<D:BlockDevice> Volume<D>{
    /// The backing device must already report its geometry. A view cannot
    /// be empty, overflow the address space or extend beyond the device.
    pub fn new(device:D,start:u64,blocks:u64,access:Access)->Result<Self,DeviceError>{
        let geometry=Geometry::capture(&device);
        if geometry.block==0||blocks==0||start.checked_add(blocks).is_none_or(|end|end>geometry.count){
            return Err(DeviceError::Unsupported);
        }
        geometry.check(&device)?;
        Ok(Self{device,start,blocks,geometry,access})
    }
    pub fn start(&self)->u64{self.start}
    pub fn access(&self)->Access{self.access}
    pub fn into_device(self)->D{self.device}
    fn check_geometry(&self)->Result<(),DeviceError>{
        self.geometry.check(&self.device)
    }
    fn translate(&self,index:u64,len:usize)->Result<u64,DeviceError>{
        if len!=self.geometry.block{return Err(DeviceError::BufferTooSmall);}
        if index>=self.blocks{return Err(DeviceError::Io);}
        // Construction validated the exclusive end; index < blocks.
        // The shared I/O guard validates backing state before the callback.
        Ok(self.start+index)
    }
}
impl<D:BlockDevice> Device for Volume<D>{
    fn name(&self)->&str{"volume"}
    fn initialize(&mut self)->Result<(),DeviceError>{
        self.check_geometry()?;self.device.initialize()?;self.check_geometry()
    }
}
impl<D:BlockDevice> BlockDevice for Volume<D>{
    fn block_size(&self)->usize{self.geometry.block}
    fn block_count(&self)->u64{self.blocks}
    fn media_identity(&self)->Option<u128>{self.device.media_identity()}
    fn validate_state(&self)->Result<(),DeviceError>{self.check_geometry()}
    fn read_block(&mut self,index:u64,out:&mut[u8])->Result<(),DeviceError>{
        let physical=self.translate(index,out.len())?;
        self.geometry.read(&mut self.device,physical,out)
    }
    fn write_block(&mut self,index:u64,data:&[u8])->Result<(),DeviceError>{
        if self.access==Access::ReadOnly{return Err(DeviceError::Unsupported);}
        let physical=self.translate(index,data.len())?;
        self.geometry.write(&mut self.device,physical,data)
    }
    fn flush(&mut self)->Result<(),DeviceError>{
        if self.access==Access::ReadOnly{return self.check_geometry();}
        self.geometry.flush(&mut self.device)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::{RamDisk,snapshot::Snapshot,read_at,write_at};
    #[test]fn snapshot_and_byte_io_stay_inside_the_volume(){
        let mut bytes=[0u8;640];
        bytes[..64].fill(0xa5);bytes[576..].fill(0x5a);
        let disk=RamDisk::new(&mut bytes,64).unwrap();
        let mut volume=Volume::new(disk,1,8,Access::ReadWrite).unwrap();
        assert_eq!((volume.start(),volume.block_count(),volume.block_size()),(1,8,64));
        let mut out=[0x99;64];let mut scratch=[0;64];
        assert_eq!(volume.read_block(8,&mut out),Err(DeviceError::Io));assert_eq!(out,[0x99;64]);
        assert_eq!(volume.write_block(u64::MAX,&out),Err(DeviceError::Io));
        assert_eq!(volume.write_block(0,&[1;63]),Err(DeviceError::BufferTooSmall));
        assert_eq!(write_at(&mut volume,511,b"xx",&mut scratch),Err(DeviceError::Io));
        assert_eq!(read_at(&mut volume,512,&mut [],&mut scratch),Ok(()));
        let mut store=Snapshot::<_,64>::new(volume,0,4).unwrap();
        assert_eq!(store.commit(b"proof"),Ok(1));
        assert_eq!(store.load(&mut out),Ok(Some(5)));assert_eq!(&out[..5],b"proof");
        let mut disk=store.into_device().into_device();
        disk.read_block(0,&mut out).unwrap();assert_eq!(out,[0xa5;64]);
        disk.read_block(9,&mut out).unwrap();assert_eq!(out,[0x5a;64]);
    }
    #[test]fn readonly_geometry_and_nested_views_are_checked(){
        let mut bytes=[0u8;32];
        let disk=RamDisk::new(&mut bytes,4).unwrap();
        let outer=Volume::new(disk,2,4,Access::ReadWrite).unwrap();
        let mut inner=Volume::new(outer,1,2,Access::ReadOnly).unwrap();
        assert_eq!(inner.write_block(0,&[9;4]),Err(DeviceError::Unsupported));
        assert_eq!(inner.read_block(2,&mut[0;4]),Err(DeviceError::Io));
        inner.initialize().unwrap();inner.flush().unwrap();
        let mut outer=inner.into_device();
        outer.write_block(1,&[1;4]).unwrap();
        let mut disk=outer.into_device();let mut out=[0;4];
        disk.read_block(3,&mut out).unwrap();assert_eq!(out,[1;4]);
        assert!(matches!(Volume::new(disk,u64::MAX,2,Access::ReadOnly),Err(DeviceError::Unsupported)));
        let disk=RamDisk::new(&mut bytes,4).unwrap();
        assert!(matches!(Volume::new(disk,0,0,Access::ReadOnly),Err(DeviceError::Unsupported)));
    }
    #[test]fn nested_volume_cannot_hide_geometry_change_during_rmw(){
        struct Changing{count:u64,reads:usize,writes:usize}
        impl Device for Changing{
            fn name(&self)->&str{"changing"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for Changing{
            fn block_size(&self)->usize{4}
            fn block_count(&self)->u64{self.count}
            fn read_block(&mut self,_:u64,out:&mut[u8])->Result<(),DeviceError>{
                self.reads+=1;out.fill(7);self.count+=1;Ok(())
            }
            fn write_block(&mut self,_:u64,_:&[u8])->Result<(),DeviceError>{self.writes+=1;Ok(())}
            fn flush(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        let outer=Volume::new(Changing{count:16,reads:0,writes:0},2,8,Access::ReadWrite).unwrap();
        let mut inner=Volume::new(outer,1,4,Access::ReadWrite).unwrap();
        assert_eq!(write_at(&mut inner,1,b"x",&mut[0;4]),Err(DeviceError::NotReady));
        assert_eq!(inner.read_block(0,&mut[0;4]),Err(DeviceError::NotReady));
        let disk=inner.into_device().into_device();
        assert_eq!((disk.reads,disk.writes),(1,0));
    }
    #[test]fn changing_device_geometry_fails_closed(){
        struct Changing{size:usize,count:u64,calls:usize}
        impl Device for Changing{
            fn name(&self)->&str{"changing"}
            fn initialize(&mut self)->Result<(),DeviceError>{self.count=3;Ok(())}
        }
        impl BlockDevice for Changing{
            fn block_size(&self)->usize{self.size}
            fn block_count(&self)->u64{self.count}
            fn read_block(&mut self,_:u64,_:&mut[u8])->Result<(),DeviceError>{self.calls+=1;Ok(())}
            fn write_block(&mut self,_:u64,_:&[u8])->Result<(),DeviceError>{self.calls+=1;Ok(())}
            fn flush(&mut self)->Result<(),DeviceError>{self.calls+=1;Ok(())}
        }
        let mut volume=Volume::new(Changing{size:4,count:8,calls:0},2,4,Access::ReadWrite).unwrap();
        assert_eq!(volume.initialize(),Err(DeviceError::NotReady));
        assert_eq!(volume.read_block(0,&mut[0;4]),Err(DeviceError::NotReady));
        assert_eq!(volume.write_block(0,&[0;4]),Err(DeviceError::NotReady));
        assert_eq!(volume.flush(),Err(DeviceError::NotReady));
        assert_eq!(volume.into_device().calls,0);
    }
}
