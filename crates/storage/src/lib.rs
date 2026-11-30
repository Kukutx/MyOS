#![no_std]
#![forbid(unsafe_code)]
//! Reference block device over caller-owned memory.
pub mod snapshot;
pub mod volume;
pub mod mbr;
pub mod gpt;
mod crc32;
use heimdall_hal::{BlockDevice, Device, DeviceError};
pub struct RamDisk<'a> { bytes: &'a mut [u8], block: usize }
impl<'a> RamDisk<'a> {
    pub fn new(bytes: &'a mut [u8], block: usize) -> Result<Self, DeviceError> {
        if block == 0 || bytes.len() % block != 0 { return Err(DeviceError::Unsupported); }
        Ok(Self { bytes, block })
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
pub fn read_at<D: BlockDevice + ?Sized>(device:&mut D, offset:u64, out:&mut [u8], scratch:&mut [u8]) -> Result<(),DeviceError> {
    let block=device.block_size();
    if block==0 || scratch.len()!=block { return Err(DeviceError::BufferTooSmall); }
    let size=device.block_count().checked_mul(block as u64).ok_or(DeviceError::Io)?;
    let end=offset.checked_add(out.len() as u64).ok_or(DeviceError::Io)?;
    if end>size { return Err(DeviceError::Io); }
    let mut pos=offset; let mut done=0;
    while done<out.len() {
        let inner=(pos % block as u64) as usize;
        let n=(block-inner).min(out.len()-done);
        if inner==0 && n==block { device.read_block(pos/block as u64,&mut out[done..done+n])?; }
        else { device.read_block(pos/block as u64,scratch)?; out[done..done+n].copy_from_slice(&scratch[inner..inner+n]); }
        pos+=n as u64; done+=n;
    }
    Ok(())
}
/// Writes bytes across block boundaries, preserving neighboring bytes.
/// A device failure can leave earlier blocks written; this is not transactional.
pub fn write_at<D: BlockDevice + ?Sized>(device:&mut D, offset:u64, input:&[u8], scratch:&mut [u8])->Result<(),DeviceError> {
    let block=device.block_size();
    if block==0 || scratch.len()!=block {return Err(DeviceError::BufferTooSmall);}
    let size=device.block_count().checked_mul(block as u64).ok_or(DeviceError::Io)?;
    if offset.checked_add(input.len() as u64).ok_or(DeviceError::Io)?>size {return Err(DeviceError::Io);}
    let mut pos=offset; let mut done=0;
    while done<input.len() {
        let inner=(pos%block as u64) as usize;
        let n=(block-inner).min(input.len()-done);
        if inner==0 && n==block {device.write_block(pos/block as u64,&input[done..done+n])?;}
        else {
            device.read_block(pos/block as u64,scratch)?;
            scratch[inner..inner+n].copy_from_slice(&input[done..done+n]);
            device.write_block(pos/block as u64,scratch)?;
        }
        pos+=n as u64;done+=n;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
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
