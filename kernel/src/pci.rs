//! Legacy x86 PCI configuration mechanism 1, bootstrap CPU only.
use core::arch::asm;
use myos_hal::pci::{Address,ConfigAccess,Error,scan};
pub struct LegacyConfig{_private:()}
impl LegacyConfig{
    /// SAFETY: caller exclusively owns PCI config I/O ports with interrupts disabled.
    pub unsafe fn new()->Self{Self{_private:()}}
}
impl ConfigAccess for LegacyConfig{
    fn read32(&mut self,a:Address,offset:u8)->Result<u32,Error>{
        if a.device>=32||a.function>=8||offset%4!=0{return Err(Error::InvalidAddress);}
        let selector=0x80000000u32|((a.bus as u32)<<16)|((a.device as u32)<<11)|((a.function as u32)<<8)|offset as u32;
        let value:u32;
        // SAFETY: construction requires exclusive access and interrupts disabled.
        unsafe{
            asm!("out dx, eax",in("dx")0xcf8u16,in("eax")selector,options(nostack,preserves_flags));
            asm!("in eax, dx",in("dx")0xcfcu16,out("eax")value,options(nostack,preserves_flags));
        }
        Ok(value)
    }
}
pub unsafe fn probe()->bool{
    let mut config=unsafe{LegacyConfig::new()};
    let mut found=false;
    scan(&mut config,0..=0,|f|{found|=f.vendor!=0&&f.vendor!=0xffff;true}).is_ok()&&found
}
