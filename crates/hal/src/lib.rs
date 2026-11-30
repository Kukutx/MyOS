#![no_std]
#![forbid(unsafe_code)]
//! Platform-facing interfaces. Implementations own device-specific state.
pub mod pci;
pub mod ata;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceError { NotReady, Unsupported, Io, BufferTooSmall }

pub trait Device {
    fn name(&self) -> &str;
    fn initialize(&mut self) -> Result<(), DeviceError>;
}
pub trait Console: Device {
    fn write(&mut self, bytes: &[u8]) -> Result<(), DeviceError>;
}
pub trait NetworkDevice: Device {
    fn mac_address(&self) -> [u8; 6];
    fn send(&mut self, frame: &[u8]) -> Result<(), DeviceError>;
    fn receive(&mut self, buffer: &mut [u8]) -> Result<usize, DeviceError>;
}

pub trait Clock {
    /// Monotonic nanoseconds with an implementation-specific epoch.
    fn now_ns(&self) -> u64;
}
pub trait BlockDevice: Device {
    fn block_size(&self) -> usize;
    fn block_count(&self) -> u64;
    /// Optional transport-provided medium identity. Some(token) must
    /// distinguish different media/instances visible to the caller, stay
    /// stable during ordinary I/O, and change on replacement or invalidating
    /// reset. Do not reuse tokens while old views may still exist.
    /// None means identity is unavailable; geometry alone is not identity.
    /// This is a consistency check, not authentication.
    fn media_identity(&self) -> Option<u128> { None }
    /// Nonmutating, no-I/O validation of already-known device state.
    /// Adapters must forward invalid backing state even if their advertised
    /// logical geometry is fixed. Drivers may report a known offline/reset
    /// state; this cannot discover a replacement that the transport missed.
    fn validate_state(&self) -> Result<(),DeviceError> { Ok(()) }
    /// Nonmutating, no-I/O preflight of known write policy. Unsupported
    /// means writes are denied before any publication is attempted. The
    /// default preserves existing backends; Ok is not a durability promise.
    fn check_write_access(&self) -> Result<(),DeviceError> { Ok(()) }
    fn read_block(&mut self, index: u64, buffer: &mut [u8]) -> Result<(), DeviceError>;
    fn write_block(&mut self, index: u64, buffer: &[u8]) -> Result<(), DeviceError>;
    fn flush(&mut self) -> Result<(), DeviceError>;
}
