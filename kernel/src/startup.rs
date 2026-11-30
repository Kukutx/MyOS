//! Ordered bootstrap stages. Failure is reported explicitly; no later stage
//! runs after a failed prerequisite.
use heimdall_hal::{Clock,Console};
use heimdall_memory::{PAGE_SIZE,pool::FramePool,regions::Regions,buddy::{Buddy,Node}};
#[derive(Debug,Clone,Copy)]
pub enum Failure{Boot,Memory,Buddy,Paging,Timer,Context,Pci,Vfs,#[cfg(feature="disk-smoke")] Disk}
impl Failure{
    pub fn message(self)->&'static[u8]{match self{
        Self::Boot=>b"HEIMDALL_FAIL_BOOT\r\n",Self::Memory=>b"HEIMDALL_FAIL_MEMORY\r\n",
        Self::Buddy=>b"HEIMDALL_FAIL_BUDDY\r\n",Self::Paging=>b"HEIMDALL_FAIL_PAGING\r\n",
        Self::Timer=>b"HEIMDALL_FAIL_TIMER\r\n",Self::Context=>b"HEIMDALL_FAIL_CONTEXT\r\n",
        Self::Pci=>b"HEIMDALL_FAIL_PCI\r\n",Self::Vfs=>b"HEIMDALL_FAIL_VFS\r\n",#[cfg(feature="disk-smoke")] Self::Disk=>b"HEIMDALL_DISK_FAILED\r\n",
    }}
}
fn buddy_probe(regions:&mut Regions<128>)->Result<(),Failure>{
    let before=regions.remaining_frames();
    let base=regions.take_aligned(4).map_err(|_|Failure::Buddy)?.ok_or(Failure::Buddy)?;
    let mut metadata=[Node::EMPTY;31];
    {
        let mut buddy=Buddy::new(base,4,&mut metadata).map_err(|_|Failure::Buddy)?;
        let a=buddy.allocate(2).map_err(|_|Failure::Buddy)?;
        let b=buddy.allocate(2).map_err(|_|Failure::Buddy)?;
        let c=buddy.allocate(3).map_err(|_|Failure::Buddy)?;
        if buddy.available()!=0{return Err(Failure::Buddy);}
        buddy.release(&b).map_err(|_|Failure::Buddy)?;
        buddy.release(&a).map_err(|_|Failure::Buddy)?;
        buddy.release(&c).map_err(|_|Failure::Buddy)?;
        if buddy.largest_order()!=Some(4){return Err(Failure::Buddy);}
    }
    regions.add_usable(base.0,base.0+16*PAGE_SIZE).map_err(|_|Failure::Buddy)?;
    if regions.remaining_frames()!=before{return Err(Failure::Buddy);}Ok(())
}
/// SAFETY: called once, from the bootstrap CPU with the real Multiboot2 pointer.
pub unsafe fn run(magic:u32,boot_info:u32,serial:&mut impl Console)->Result<(),Failure>{
    if magic!=0x36d76289{return Err(Failure::Boot);}
    unsafe{crate::paging::protect_identity()}.map_err(|_|Failure::Paging)?;
    let _=serial.write(b"HEIMDALL_PROTECTION_OK\r\nHEIMDALL_STACK_GUARDS_OK\r\n");
    let mut regions=unsafe{crate::boot::initialize(boot_info)}.map_err(|_|Failure::Boot)?;
    buddy_probe(&mut regions)?;
    let _=serial.write(b"HEIMDALL_BUDDY_OK\r\n");
    let mut pool=FramePool::<128,64>::new(regions);
    let initial=pool.available();let frame=pool.allocate().map_err(|_|Failure::Memory)?;
    unsafe{crate::paging::probe(frame.frame())}.map_err(|_|Failure::Paging)?;
    pool.release(&frame).map_err(|_|Failure::Memory)?;
    if pool.available()!=initial{return Err(Failure::Memory);}
    let _=serial.write(b"HEIMDALL_PAGING_OK\r\nHEIMDALL_MEMORY_OK\r\n");
    unsafe{crate::address_space::probe(&mut pool)}.map_err(|_|Failure::Paging)?;
    let _=serial.write(b"HEIMDALL_ADDRESS_SPACES_OK\r\n");
    unsafe{crate::address_space::sparse_probe(&mut pool)}.map_err(|_|Failure::Paging)?;
    let _=serial.write(b"HEIMDALL_SPARSE_PAGING_OK\r\n");
    unsafe{crate::interrupts::initialize();}
    let clock=crate::interrupts::PitClock;
    while clock.ticks()<3{unsafe{clock.wait_tick();}}
    if clock.now_ns()==0{return Err(Failure::Timer);}
    let _=serial.write(b"HEIMDALL_TIMER_OK\r\n");
    if !unsafe{crate::user::initialize()}{return Err(Failure::Context);}
    unsafe{crate::address_space::user_probe(&mut pool,serial)}.map_err(|_|Failure::Paging)?;
    let _=serial.write(b"HEIMDALL_USER_ISOLATION_OK\r\nHEIMDALL_USER_FAULT_BOUNDARY_OK\r\n");
    unsafe{crate::address_space::preemption_probe(&mut pool)}.map_err(|_|Failure::Context)?;
    let _=serial.write(b"HEIMDALL_USER_PREEMPTION_OK\r\nHEIMDALL_USER_FPU_OK\r\n");
    unsafe{crate::address_space::elf_probe(&mut pool)}.map_err(|_|Failure::Context)?;
    let _=serial.write(b"HEIMDALL_ELF_OK\r\n");
    unsafe{crate::process::probe(&mut pool)}.map_err(|_|Failure::Context)?;
    let _=serial.write(b"HEIMDALL_SYSCALL_OK\r\n");
    unsafe{crate::process::manager_probe(&mut pool)}.map_err(|_|Failure::Context)?;
    let _=serial.write(b"HEIMDALL_PROCESS_MANAGER_OK\r\n");
    unsafe{crate::process::sleep_probe(&mut pool)}.map_err(|_|Failure::Context)?;
    let _=serial.write(b"HEIMDALL_PROCESS_SLEEP_OK\r\n");
    unsafe{crate::process::ipc_probe(&mut pool,serial)}.map_err(|_|Failure::Context)?;
    let _=serial.write(b"HEIMDALL_PROCESS_IPC_OK\r\n");
    unsafe{crate::process::anonymous_probe(&mut pool)}.map_err(|_|Failure::Context)?;
    let _=serial.write(b"HEIMDALL_ANONYMOUS_MEMORY_OK\r\n");
    unsafe{crate::process::file_probe(&mut pool)}.map_err(|_|Failure::Context)?;
    let _=serial.write(b"HEIMDALL_PROCESS_FILES_OK\r\n");
    unsafe{crate::process::quota_probe(&mut pool)}.map_err(|_|Failure::Context)?;
    let _=serial.write(b"HEIMDALL_PROCESS_QUOTA_OK\r\n");
    unsafe{crate::process::execution_budget_probe(&mut pool)}.map_err(|_|Failure::Context)?;
    let _=serial.write(b"HEIMDALL_EXECUTION_BUDGET_OK\r\n");
    if !unsafe{crate::context::probe()}{return Err(Failure::Context);}
    let _=serial.write(b"HEIMDALL_CONTEXT_OK\r\nHEIMDALL_IPC_OK\r\nHEIMDALL_IPC_BLOCK_WAKE_OK\r\nHEIMDALL_DEADLINES_OK\r\n");
    if !unsafe{crate::pci::probe()}{return Err(Failure::Pci);}
    let _=serial.write(b"HEIMDALL_PCI_OK\r\n");
    crate::filesystem::probe().map_err(|_|Failure::Vfs)?;
    let _=serial.write(b"HEIMDALL_VFS_OK\r\n");
    #[cfg(feature="disk-smoke")]
    match unsafe{crate::ata::persistence_probe()}.map_err(|e|{e.report(serial);Failure::Disk})?{
        false=>{let _=serial.write(b"HEIMDALL_DISK_WRITTEN\r\n");}
        true=>{let _=serial.write(b"HEIMDALL_DISK_REOPENED\r\n");}
    }
    Ok(())
}
