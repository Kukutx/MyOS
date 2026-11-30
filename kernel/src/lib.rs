#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
mod serial;
mod boot;
mod interrupts;
mod paging;
mod address_space;
mod user;
mod process;
mod context;
mod pci;
mod filesystem;
mod startup;
#[cfg(feature="disk-smoke")]
mod ata;
use core::{arch::asm,panic::PanicInfo};
use heimdall_hal::{Console,Device};
#[no_mangle]
pub extern "C" fn kernel_main(magic:u32,boot_info:u32)->!{
    let mut serial=serial::Serial::new();
    if serial.initialize().is_ok(){
        match unsafe{startup::run(magic,boot_info,&mut serial)}{
            Ok(())=>{let _=serial.write(b"HEIMDALL_RUST_BOOT_OK\r\n");}
            Err(error)=>{let _=serial.write(error.message());}
        }
    }
    halt()
}
fn halt() -> ! {
    loop { unsafe { asm!("cli", "hlt", options(nomem, nostack)); } }
}
#[panic_handler]
fn panic(_: &PanicInfo) -> ! { halt() }
