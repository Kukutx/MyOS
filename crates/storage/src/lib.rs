#![no_std]
#![forbid(unsafe_code)]
//! Reference block device over caller-owned memory.
pub mod snapshot;
pub mod volume;
pub mod mbr;
pub mod gpt;
mod crc32;
use heimdall_hal::{BlockDevice, Device, DeviceError};
use heimdall_identity::{Domain,Issuer};
pub struct RamDisk<'a> { bytes: &'a mut [u8], block: usize, identity:Domain }
impl<'a> RamDisk<'a> {
    pub fn new(bytes: &'a mut [u8], block: usize) -> Result<Self, DeviceError> {
        if block == 0 || bytes.len() % block != 0 { return Err(DeviceError::Unsupported); }
        let identity=Issuer::new().issue().map_err(|_|DeviceError::NotReady)?;
        Ok(Self { bytes, block, identity })
    }
    fn offset(&self, index: u64) -> Result<usize,DeviceError> {
        if index >= self.block_count() { return Err(DeviceError::Io); }
        usize::try_from(index).ok().and_then(|i|i.checked_mul(self.block)).ok_or(DeviceError::Io)
    }
}
impl Device for RamDisk<'_> {
    fn name(&self) -> &str { "ramdisk" }
    fn initialize(&mut self) -> Result<(),DeviceError> { Ok(()) }
}
impl BlockDevice for RamDisk<'_> {
    fn block_size(&self) -> usize { self.block }
    fn block_count(&self) -> u64 { (self.bytes.len()/self.block) as u64 }
    fn media_identity(&self)->Option<u128>{Some(self.identity.token())}
    fn read_block(&mut self, index:u64, buffer:&mut [u8]) -> Result<(),DeviceError> {
        if buffer.len()!=self.block { return Err(DeviceError::BufferTooSmall); }
        let start=self.offset(index)?; buffer.copy_from_slice(&self.bytes[start..start+self.block]); Ok(())
    }
    fn write_block(&mut self, index:u64, buffer:&[u8]) -> Result<(),DeviceError> {
        if buffer.len()!=self.block { return Err(DeviceError::BufferTooSmall); }
        let start=self.offset(index)?; self.bytes[start..start+self.block].copy_from_slice(buffer); Ok(())
    }
    fn flush(&mut self) -> Result<(),DeviceError> { Ok(()) }
}
// Capture the geometry once per operation, and verify it before every
// subsequent callback. A hot-plug or reconfigured device must not be used
// with stale block arithmetic or a changed reported medium identity.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct Geometry{block:usize,count:u64,identity:Option<u128>}
impl Geometry{
    fn capture<D:BlockDevice+?Sized>(device:&D)->Self{
        Self{block:device.block_size(),count:device.block_count(),identity:device.media_identity()}
    }
    fn range<D:BlockDevice+?Sized>(device:&D,offset:u64,len:usize,scratch:usize)->Result<Self,DeviceError>{
        let geometry=Self::capture(device);let block=geometry.block;let count=geometry.count;
        if block==0||scratch!=block{return Err(DeviceError::BufferTooSmall);}
        // Compute capacity in a wider integer: a valid u64 byte offset
        // can still address a disk whose total byte capacity exceeds u64.
        let end=offset.checked_add(u64::try_from(len).map_err(|_|DeviceError::Io)?).ok_or(DeviceError::Io)?;
        if u128::from(end)>u128::from(count)*block as u128{return Err(DeviceError::Io);}
        geometry.check(device)?;
        Ok(geometry)
    }
    fn check<D:BlockDevice+?Sized>(&self,device:&D)->Result<(),DeviceError>{
        device.validate_state()?;
        if Self::capture(device)!=*self{return Err(DeviceError::NotReady);}
        Ok(())
    }
    fn read<D:BlockDevice+?Sized>(&self,device:&mut D,index:u64,out:&mut[u8])->Result<(),DeviceError>{
        self.check(device)?;
        device.read_block(index,out)?;
        self.check(device)
    }
    fn write<D:BlockDevice+?Sized>(&self,device:&mut D,index:u64,input:&[u8])->Result<(),DeviceError>{
        self.check(device)?;
        device.check_write_access()?;
        self.check(device)?;
        device.write_block(index,input)?;
        self.check(device)
    }
}
// Persistent bindings differ from short-lived geometry checks: once an
// invalid backing state is observed, an existing view must never resurrect.
// AtomicBool preserves the backing device's Send/Sync auto-traits.
struct Binding{geometry:Geometry,invalidated:core::sync::atomic::AtomicBool}
// A callback that unwinds did not complete its state check. Retire the
// binding without requiring std::panic or any unsafe code. On abort this
// guard need not run, because the instance cannot be reused.
struct InFlight<'a>{binding:&'a Binding,completed:bool}
impl Drop for InFlight<'_>{
    fn drop(&mut self){
        if !self.completed{self.binding.retire();}
    }
}
impl Binding{
    fn new(geometry:Geometry)->Self{
        Self{geometry,invalidated:core::sync::atomic::AtomicBool::new(false)}
    }
    fn invalidated(&self)->bool{
        self.invalidated.load(core::sync::atomic::Ordering::Relaxed)
    }
    fn retire(&self){
        self.invalidated.store(true,core::sync::atomic::Ordering::Relaxed);
    }
    fn guarded<T>(&self,call:impl FnOnce()->T)->T{
        let mut guard=InFlight{binding:self,completed:false};
        let result=call();
        guard.completed=true;
        result
    }
    fn check<D:BlockDevice+?Sized>(&self,device:&D)->Result<(),DeviceError>{
        if self.invalidated(){return Err(DeviceError::NotReady);}
        self.guarded(||{
            if let Err(e)=self.geometry.check(device){
                self.retire();return Err(e);
            }
            Ok(())
        })
    }
    // Always check state after a callback, even when it returns an error.
    // Preserve the first error; a stable-state I/O failure alone does not
    // retire the binding.
    fn operation<D:BlockDevice+?Sized>(&self,device:&mut D,call:impl FnOnce(&mut D)->Result<(),DeviceError>)->Result<(),DeviceError>{
        self.guarded(||{
            self.check(device)?;
            let result=call(device);
            let state=self.check(device);
            result.and(state)
        })
    }
    fn read<D:BlockDevice+?Sized>(&self,device:&mut D,index:u64,out:&mut[u8])->Result<(),DeviceError>{
        self.operation(device,|device|device.read_block(index,out))
    }
    fn write<D:BlockDevice+?Sized>(&self,device:&mut D,index:u64,data:&[u8])->Result<(),DeviceError>{
        self.operation(device,|device|{
            device.check_write_access()?;
            self.check(device)?;
            device.write_block(index,data)
        })
    }
    fn flush<D:BlockDevice+?Sized>(&self,device:&mut D)->Result<(),DeviceError>{
        self.operation(device,|device|device.flush())
    }
}
/// Read bytes across logical block boundaries. On a device error, earlier
/// chunks (and the current callback's destination) may already be modified.
pub fn read_at<D: BlockDevice + ?Sized>(device:&mut D, offset:u64, out:&mut [u8], scratch:&mut [u8]) -> Result<(),DeviceError> {
    let geometry=Geometry::range(device,offset,out.len(),scratch.len())?;
    let block=geometry.block;
    let mut pos=offset; let mut done=0;
    while done<out.len() {
        let inner=(pos % block as u64) as usize;
        let n=(block-inner).min(out.len()-done);
        if inner==0 && n==block {
            geometry.read(device,pos/block as u64,&mut out[done..done+n])?;
        } else {
            geometry.read(device,pos/block as u64,scratch)?;
            out[done..done+n].copy_from_slice(&scratch[inner..inner+n]);
        }
        pos+=n as u64; done+=n;
    }
    Ok(())
}
/// Writes bytes across block boundaries, preserving neighboring bytes.
/// A device failure can leave earlier blocks written; this is not transactional.
/// Geometry changes stop further callbacks, including the write half of RMW.
pub fn write_at<D: BlockDevice + ?Sized>(device:&mut D, offset:u64, input:&[u8], scratch:&mut [u8])->Result<(),DeviceError> {
    let geometry=Geometry::range(device,offset,input.len(),scratch.len())?;
    if !input.is_empty(){
        device.check_write_access()?;
        geometry.check(device)?;
    }
    let block=geometry.block;
    let mut pos=offset; let mut done=0;
    while done<input.len() {
        let inner=(pos%block as u64) as usize;
        let n=(block-inner).min(input.len()-done);
        if inner==0 && n==block {geometry.write(device,pos/block as u64,&input[done..done+n])?;}
        else {
            geometry.read(device,pos/block as u64,scratch)?;
            scratch[inner..inner+n].copy_from_slice(&input[done..done+n]);
            geometry.write(device,pos/block as u64,scratch)?;
        }
        pos+=n as u64;done+=n;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Changing{count:u64,reads:usize,writes:usize,change_on_read:bool,change_on_write:bool}
    impl Device for Changing{
        fn name(&self)->&str{"changing"}
        fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
    }
    impl BlockDevice for Changing{
        fn block_size(&self)->usize{4}
        fn block_count(&self)->u64{self.count}
        fn read_block(&mut self,_:u64,out:&mut[u8])->Result<(),DeviceError>{
            self.reads+=1;out.fill(7);
            if self.change_on_read{self.count-=1;}
            Ok(())
        }
        fn write_block(&mut self,_:u64,_:&[u8])->Result<(),DeviceError>{
            self.writes+=1;if self.change_on_write{self.count-=1;}Ok(())
        }
        fn flush(&mut self)->Result<(),DeviceError>{Ok(())}
    }
    #[test]
    fn write_policy_changes_stop_later_blocks_and_rmw_publication(){
        struct Policy{allowed:bool,reads:usize,writes:usize}
        impl Device for Policy{
            fn name(&self)->&str{"policy"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for Policy{
            fn block_size(&self)->usize{4}
            fn block_count(&self)->u64{8}
            fn check_write_access(&self)->Result<(),DeviceError>{
                if self.allowed{Ok(())}else{Err(DeviceError::Unsupported)}
            }
            fn read_block(&mut self,_:u64,out:&mut[u8])->Result<(),DeviceError>{
                self.reads+=1;out.fill(7);self.allowed=false;Ok(())
            }
            fn write_block(&mut self,_:u64,_:&[u8])->Result<(),DeviceError>{
                self.writes+=1;self.allowed=false;Ok(())
            }
            fn flush(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        let mut disk=Policy{allowed:true,reads:0,writes:0};
        assert_eq!(write_at(&mut disk,0,&[1;8],&mut[0;4]),Err(DeviceError::Unsupported));
        assert_eq!((disk.reads,disk.writes),(0,1));
        disk.allowed=true;
        assert_eq!(write_at(&mut disk,1,b"x",&mut[0;4]),Err(DeviceError::Unsupported));
        assert_eq!((disk.reads,disk.writes),(1,1));
        let mut volume=volume::Volume::new(disk,0,8,volume::Access::ReadWrite).unwrap();
        assert_eq!(volume.write_block(0,&[0;4]),Err(DeviceError::Unsupported));
        assert!(volume.validate_state().is_ok());
        let disk=volume.into_device();
        assert_eq!((disk.reads,disk.writes),(1,1));
    }
    #[test]
    fn denied_nested_write_does_not_read_or_modify_scratch(){
        use crate::volume::{Volume,Access};
        let disk=Changing{count:4,reads:0,writes:0,change_on_read:false,change_on_write:false};
        let inner=Volume::new(disk,0,4,Access::ReadOnly).unwrap();
        let mut outer=Volume::new(inner,0,4,Access::ReadWrite).unwrap();
        let mut scratch=[0x55;4];
        assert_eq!(write_at(&mut outer,1,b"x",&mut scratch),Err(DeviceError::Unsupported));
        assert_eq!(scratch,[0x55;4]);
        let disk=outer.into_device().into_device();
        assert_eq!((disk.reads,disk.writes),(0,0));
    }
    #[test]
    fn geometry_changes_stop_later_callbacks_and_rmw_write(){
        let mut disk=Changing{count:4,reads:0,writes:0,change_on_read:true,change_on_write:false};
        let mut scratch=[0;4];let mut out=[0x55;2];
        assert_eq!(write_at(&mut disk,1,b"x",&mut scratch),Err(DeviceError::NotReady));
        assert_eq!((disk.reads,disk.writes),(1,0));
        assert_eq!(read_at(&mut disk,1,&mut out,&mut scratch),Err(DeviceError::NotReady));
        assert_eq!(out,[0x55;2]);assert_eq!(disk.reads,2);
        let mut disk=Changing{count:4,reads:0,writes:0,change_on_read:false,change_on_write:true};
        assert_eq!(write_at(&mut disk,0,&[1;8],&mut scratch),Err(DeviceError::NotReady));
        assert_eq!((disk.reads,disk.writes),(0,1));
    }
    #[test]
    fn same_geometry_media_replacement_stops_read_modify_write(){
        struct Replaced{identity:Option<u128>,reads:usize,writes:usize}
        impl Device for Replaced{
            fn name(&self)->&str{"replacement"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for Replaced{
            fn block_size(&self)->usize{64}
            fn block_count(&self)->u64{8}
            fn media_identity(&self)->Option<u128>{self.identity}
            fn read_block(&mut self,_:u64,out:&mut[u8])->Result<(),DeviceError>{
                self.reads+=1;out.fill(0);self.identity=Some(2);Ok(())
            }
            fn write_block(&mut self,_:u64,_:&[u8])->Result<(),DeviceError>{self.writes+=1;Ok(())}
            fn flush(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        for identity in [None,Some(1)]{
            let mut disk=Replaced{identity,reads:0,writes:0};
            assert_eq!(write_at(&mut disk,1,b"x",&mut[0;64]),Err(DeviceError::NotReady));
            assert_eq!((disk.reads,disk.writes),(1,0));
            let disk=Replaced{identity,reads:0,writes:0};
            let mut snapshot=snapshot::Snapshot::<_,64>::new(disk,0,4).unwrap();
            assert_eq!(snapshot.commit(b"x"),Err(snapshot::Error::Device(DeviceError::NotReady)));
            assert!(!snapshot.recovery_required());
            let disk=snapshot.into_device();assert_eq!((disk.reads,disk.writes),(1,0));
        }
    }
    #[test]
    fn large_capacity_does_not_overflow_addressable_byte_ranges(){
        let mut disk=Changing{count:u64::MAX,reads:0,writes:0,change_on_read:false,change_on_write:false};
        let mut scratch=[0;4];let mut out=[0;4];
        assert_eq!(read_at(&mut disk,u64::MAX-7,&mut out,&mut scratch),Ok(()));
        assert_eq!(out,[7;4]);assert_eq!(disk.reads,1);
        assert_eq!(write_at(&mut disk,u64::MAX,&[1],&mut scratch),Err(DeviceError::Io));
        assert_eq!(disk.writes,0);
    }
    #[test]
    fn unaligned_writes_preserve_neighbors() {
        let mut bytes=[1u8;8]; let mut disk=RamDisk::new(&mut bytes,4).unwrap();
        let mut scratch=[0;4]; let mut out=[0;8];
        write_at(&mut disk,2,&[2,3,4,5],&mut scratch).unwrap();
        read_at(&mut disk,0,&mut out,&mut scratch).unwrap();
        assert_eq!(out,[1,1,2,3,4,5,1,1]);
        assert!(write_at(&mut disk,7,&[8,9],&mut scratch).is_err());
    }
    #[test]
    fn cross_block_and_bounds() {
        let mut bytes=[0u8;8]; let mut disk=RamDisk::new(&mut bytes,4).unwrap();
        disk.write_block(0,&[1,2,3,4]).unwrap(); disk.write_block(1,&[5,6,7,8]).unwrap();
        let mut out=[0;4]; let mut scratch=[0;4];
        read_at(&mut disk,2,&mut out,&mut scratch).unwrap();
        assert_eq!(out,[3,4,5,6]);
        assert!(read_at(&mut disk,6,&mut out,&mut scratch).is_err());
    }
}
