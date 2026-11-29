//! x86_64 Multiboot2 adapter; bootstrap maps the first 1 GiB.
use heimdallos_boot_protocol::BootInfo;
use heimdallos_memory::regions::Regions;
const MAP_END:u64=1<<30;
const MAX_INFO:u64=1<<20;
extern "C" { static __kernel_start:u8; static __kernel_end:u8; }
/// Caller must supply the actual GRUB boot pointer, readable in the identity map.
pub unsafe fn initialize(address:u32)->Result<Regions<128>,()> {
    let address=u64::from(address);
    if address<0x1000 || address%8!=0 || address.checked_add(8).ok_or(())?>MAP_END {return Err(());}
    let ptr=address as *const u8;
    // SAFETY: boot contract and mapping bounds above.
    let len=unsafe { core::ptr::read_unaligned(ptr.cast::<u32>()) } as u64;
    let end=address.checked_add(len).ok_or(())?;
    if !(16..=MAX_INFO).contains(&len) || end>MAP_END {return Err(());}
    // SAFETY: validated range lies within identity map; GRUB owns its contents.
    let bytes=unsafe {core::slice::from_raw_parts(ptr,len as usize)};
    let info=BootInfo::parse(bytes).map_err(|_|())?;
    let mut regions=Regions::new();
    for r in info.memory_regions().filter(|r|r.available()) {
        let end=r.start.checked_add(r.length).ok_or(())?.min(MAP_END);
        if r.start<end { regions.add_usable(r.start,end).map_err(|_|())?; }
    }
    for r in info.memory_regions().filter(|r|!r.available()) {
        let end=r.start.checked_add(r.length).ok_or(())?.min(MAP_END);
        if r.start<end {regions.reserve(r.start,end).map_err(|_|())?;}
    }
    regions.reserve(0,0x100000).map_err(|_|())?;
    regions.reserve(core::ptr::addr_of!(__kernel_start) as u64,core::ptr::addr_of!(__kernel_end) as u64).map_err(|_|())?;
    regions.reserve(address,end).map_err(|_|())?;
    for m in info.modules() {regions.reserve(m.start,m.end).map_err(|_|())?;}
    Ok(regions)
}
