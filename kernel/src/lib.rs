#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
mod serial;
mod boot;
mod interrupts;
mod paging;
mod context;
mod pci;
mod filesystem;
#[cfg(feature="disk-smoke")]
mod ata;
use core::{arch::asm, panic::PanicInfo};
use myos_hal::{Clock, Console, Device};
use myos_memory::pool::FramePool;

#[no_mangle]
pub extern "C" fn kernel_main(magic: u32, boot_info: u32) -> ! {
    let mut serial = serial::Serial::new();
    if serial.initialize().is_ok() {
        if magic != 0x36d76289 {
            let _ = serial.write(b"MYOS: invalid Multiboot2 magic\r\n");
        } else {
            // SAFETY: Multiboot2 entry supplies its boot-info address.
            match unsafe { boot::initialize(boot_info) } {
                Ok(frames) if frames.remaining_frames() > 0 => {
                    let mut pool=FramePool::<128,64>::new(frames);
                    let initial=pool.available();
                    if let Ok(frame)=pool.allocate() {
                        // SAFETY: allocated frame is exclusively owned and identity mapped.
                        let mapped=unsafe {paging::probe(frame.frame())}.is_ok();
                        if mapped && pool.release(&frame).is_ok() && pool.available()==initial {
                            let _=serial.write(b"MYOS_PAGING_OK\r\n");
                            let _=serial.write(b"MYOS_MEMORY_OK\r\n");
                            // SAFETY: bootstrap CPU, interrupts remain disabled.
                            unsafe {interrupts::initialize();}
                            let clock=interrupts::PitClock;
                            while clock.ticks()<3 {unsafe {clock.wait_tick();}}
                            if clock.now_ns()>0 {
                                let _=serial.write(b"MYOS_TIMER_OK\r\n");
                                // SAFETY: boot CPU, interrupts disabled after wait_tick.
                                if unsafe{context::probe()} {
                                    let _=serial.write(b"MYOS_CONTEXT_OK\r\nMYOS_IPC_OK\r\n");
                                    if unsafe{pci::probe()} {
                                        let _=serial.write(b"MYOS_PCI_OK\r\n");
                                        if filesystem::probe().is_ok(){
                                            let _=serial.write(b"MYOS_VFS_OK\r\n");
                                            #[cfg(feature="disk-smoke")]
                                            match unsafe{ata::persistence_probe()}{
                                                Ok(false)=>{let _=serial.write(b"MYOS_DISK_WRITTEN\r\n");}
                                                Ok(true)=>{let _=serial.write(b"MYOS_DISK_REOPENED\r\n");}
                                                Err(_)=>{let _=serial.write(b"MYOS_DISK_FAILED\r\n");halt();}
                                            }
                                            let _=serial.write(b"MYOS_RUST_BOOT_OK\r\n");
                                        }
                                    }
                                }
                            }
                        }
                    }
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
