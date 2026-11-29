#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
mod serial;
use core::{arch::asm, panic::PanicInfo};
use myos_core::device::{Console, Device};

#[no_mangle]
pub extern "C" fn kernel_main(magic: u32, _boot_info: u32) -> ! {
    let mut serial = serial::Serial::new();
    if serial.initialize().is_ok() {
        if magic != 0x36d76289 {
            let _ = serial.write(b"MYOS: invalid Multiboot2 magic\r\n");
        } else {
            let _ = serial.write(b"MYOS_RUST_BOOT_OK\r\n");
        }
    }
    halt()
}
fn halt() -> ! {
    loop {
        // SAFETY: this is the freestanding kernel on its boot CPU.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)); }
    }
}
#[panic_handler]
fn panic(_: &PanicInfo) -> ! { halt() }
