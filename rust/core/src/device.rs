//! Platform-facing interfaces. Implementations own device-specific state.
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
