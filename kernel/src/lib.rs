#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
mod serial;
mod boot;
use core::{arch::asm, panic::PanicInfo};
use myos_hal::{Console, Device};

#[no_mangle]
pub extern "C" fn kernel_main(magic: u32, boot_info: u32) -> ! {
    let mut serial = serial::Serial::new();
    if serial.initialize().is_ok() {
        if magic != 0x36d76289 {
            let _ = serial.write(b"MYOS: invalid Multiboot2 magic\r\n");
        } else {
            // SAFETY: Multiboot2 entry supplies its boot-info address.
            match unsafe { boot::initialize(boot_info) } {
                Ok(mut frames) if frames.remaining_frames() > 0 => {
                    let _ = frames.allocate();
                    let _ = serial.write(b"MYOS_MEMORY_OK\r\nMYOS_RUST_BOOT_OK\r\n");
                }
                _ => { let _ = serial.write(b"MYOS: memory initialization failed\r\n"); }
            }
        }
    }
    halt()
}
fn halt() -> ! {
    loop { unsafe { asm!("cli", "hlt", options(nomem, nostack)); } }
}
#[panic_handler]
fn panic(_: &PanicInfo) -> ! { halt() }
