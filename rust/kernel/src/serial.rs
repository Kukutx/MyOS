use core::arch::asm;
use myos_core::device::{Console, Device, DeviceError};
const BASE: u16 = 0x3f8;
pub struct Serial { ready: bool }
impl Serial {
    pub const fn new() -> Self { Self { ready: false } }
}
fn out(port: u16, value: u8) {
    // SAFETY: callers use the COM1 I/O registers in a privileged x86 kernel.
    unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags)); }
}
fn input(port: u16) -> u8 {
    let value: u8;
    // SAFETY: callers use the COM1 I/O registers in a privileged x86 kernel.
    unsafe { asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags)); }
    value
}
impl Device for Serial {
    fn name(&self) -> &str { "COM1" }
    fn initialize(&mut self) -> Result<(), DeviceError> {
        out(BASE + 1, 0); out(BASE + 3, 0x80);
        out(BASE, 3); out(BASE + 1, 0);
        out(BASE + 3, 3); out(BASE + 2, 0xc7);
        out(BASE + 4, 0x0b);
        self.ready = input(BASE + 5) != 0xff;
        if self.ready { Ok(()) } else { Err(DeviceError::NotReady) }
    }
}
impl Console for Serial {
    fn write(&mut self, bytes: &[u8]) -> Result<(), DeviceError> {
        if !self.ready { return Err(DeviceError::NotReady); }
        for &byte in bytes {
            let mut ready = false;
            for _ in 0..100_000 {
                if input(BASE + 5) & 0x20 != 0 { ready = true; break; }
                core::hint::spin_loop();
            }
            if !ready { return Err(DeviceError::Io); }
            out(BASE, byte);
        }
        Ok(())
    }
}
