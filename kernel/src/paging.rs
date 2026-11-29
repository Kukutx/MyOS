//! Single-CPU x86_64 mapper for a reserved 2 MiB virtual window.
//! Physical frames must be exclusively owned and remain live until unmapped.
use core::{arch::asm, ptr::{addr_of_mut, read_volatile, write_volatile}};
use heimdall_memory::{Frame, PAGE_SIZE};
const BASE:u64=1<<30;
const PAGES:usize=512;
const PRESENT:u64=1;
const WRITABLE:u64=2;
const NX:u64=1<<63;
const LARGE:u64=1<<7;
const PROTECTED_PAGES:usize=4096;
const ADDRESS_MASK:u64=0x000f_ffff_ffff_f000;
extern "C" { static mut heimdall_pdpt:[u64;PAGES]; static mut heimdall_identity_pd:[u64;PAGES]; static mut heimdall_identity_pts:[u64;PROTECTED_PAGES];
static heimdall_boot_stack_guard:[u8;4096]; static __text_start:u8; static __text_end:u8; static __rodata_start:u8; static __rodata_end:u8; static mut heimdall_window_pd:[u64;PAGES]; static mut heimdall_window_pt:[u64;PAGES]; }
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error { BadIndex, BadFrame, Occupied, Missing, AlreadyInitialized, UnsupportedCpu, Protection }
// CPUID is guaranteed on x86_64. Retain compatibility with toolchains
// where the intrinsic was declared unsafe as well as current safe signatures.
#[allow(unused_unsafe)]
fn cpuid(leaf:u32)->core::arch::x86_64::CpuidResult{
    unsafe{core::arch::x86_64::__cpuid(leaf)}
}
/// SAFETY: bootstrap CPU, interrupts disabled, current identity map active.
pub unsafe fn protect_identity()->Result<(),Error>{
    // Require NX rather than silently falling back to writable executable data.
    let max=cpuid(0x80000000).eax;
    if max<0x80000001||cpuid(0x80000001).edx&(1<<20)==0{
        return Err(Error::UnsupportedCpu);
    }
    let text_start=core::ptr::addr_of!(__text_start) as u64;
    let text_end=core::ptr::addr_of!(__text_end) as u64;
    let ro_start=core::ptr::addr_of!(__rodata_start) as u64;
    let ro_end=core::ptr::addr_of!(__rodata_end) as u64;
    let bound=PROTECTED_PAGES as u64*PAGE_SIZE;
    if text_start%PAGE_SIZE!=0||ro_start%PAGE_SIZE!=0||
        text_start>=text_end||text_end>ro_start||ro_start>ro_end||ro_end>bound{return Err(Error::Protection);}
    let task_guards=crate::context::guard_pages();
    let guards=[core::ptr::addr_of!(heimdall_boot_stack_guard) as u64,task_guards[0],task_guards[1],crate::user::guard_page()];
    if guards.iter().any(|g|*g<ro_end||*g>=bound-PAGE_SIZE||*g%PAGE_SIZE!=0)||
        guards.iter().enumerate().any(|(i,g)|guards[..i].contains(g)){return Err(Error::Protection);}
    let pd=addr_of_mut!(heimdall_identity_pd).cast::<u64>();
    let pt=addr_of_mut!(heimdall_identity_pts).cast::<u64>();
    let lo:u32;let hi:u32;
    unsafe{
        asm!("rdmsr",in("ecx")0xc0000080u32,out("eax")lo,out("edx")hi,options(nostack,preserves_flags));
        asm!("wrmsr",in("ecx")0xc0000080u32,in("eax")(lo|(1<<11)),in("edx")hi,options(nostack,preserves_flags));
        for i in 0..PROTECTED_PAGES{
            let address=i as u64*PAGE_SIZE;
            let flags=if i==0||guards.contains(&address){0}
                else if (text_start..text_end).contains(&address){PRESENT}
                else if (ro_start..ro_end).contains(&address){PRESENT|NX}
                else{PRESENT|WRITABLE|NX};
            write_volatile(pt.add(i),if flags==0{0}else{address|flags});
        }
        let cr3:u64;let cr0:u64;
        asm!("mov {}, cr3",out(reg)cr3,options(nostack,preserves_flags));
        asm!("mov {}, cr0",out(reg)cr0,options(nostack,preserves_flags));
        if cr0&(1<<16)==0{return Err(Error::Protection);}
        for i in 0..PAGES{
            let value=if i<PROTECTED_PAGES/PAGES{
                (pt.add(i*PAGES) as u64)|PRESENT|WRITABLE
            }else{
                ((i as u64)<<21)|PRESENT|WRITABLE|LARGE|NX
            };
            write_volatile(pd.add(i),value);
        }
        // Reload CR3 after all table writes. No global pages are installed.
        asm!("mov cr3, {}",in(reg)cr3,options(nostack,preserves_flags));
        let code=read_volatile(pt.add((text_start/PAGE_SIZE) as usize));
        let data=read_volatile(pt.add((pt as u64/PAGE_SIZE) as usize));
        let ro=read_volatile(pt.add((ro_start/PAGE_SIZE) as usize));
        for guard in guards{
            let index=(guard/PAGE_SIZE) as usize;
            if read_volatile(pt.add(index))!=0||
                read_volatile(pt.add(index+1))&(PRESENT|WRITABLE|NX)!=(PRESENT|WRITABLE|NX){return Err(Error::Protection);}
        }
        if read_volatile(pt)!=0||code&(PRESENT|WRITABLE|NX)!=PRESENT||
            data&(PRESENT|WRITABLE|NX)!=(PRESENT|WRITABLE|NX)||
            ro&(PRESENT|WRITABLE|NX)!=(PRESENT|NX){return Err(Error::Protection);}
    }
    Ok(())
}
pub struct Window { _private: () }
impl Window {
    /// SAFETY: call once with interrupts disabled, on the boot CPU. The
    /// bootstrap's identity map must still be active and these tables reserved.
    pub unsafe fn initialize()->Result<Self,Error>{
        let pdpt=addr_of_mut!(heimdall_pdpt).cast::<u64>();
        let pd=addr_of_mut!(heimdall_window_pd).cast::<u64>();
        let pt=addr_of_mut!(heimdall_window_pt).cast::<u64>();
        unsafe {
            if read_volatile(pdpt.add(1))&PRESENT!=0{return Err(Error::AlreadyInitialized);}
            for i in 0..PAGES{write_volatile(pd.add(i),0);write_volatile(pt.add(i),0);}
            write_volatile(pd,(pt as u64)|PRESENT|WRITABLE);
            write_volatile(pdpt.add(1),(pd as u64)|PRESENT|WRITABLE);
        }
        Ok(Self{_private:()})
    }
    fn address(index:usize)->Result<u64,Error>{
        if index>=PAGES{return Err(Error::BadIndex);}
        Ok(BASE+index as u64*PAGE_SIZE)
    }
    /// SAFETY: caller owns the physical frame and must not release it before
    /// unmapping. All access through aliases must obey Rust aliasing rules.
    pub unsafe fn map(&mut self,index:usize,frame:Frame,writable:bool)->Result<u64,Error>{
        let address=Self::address(index)?;
        if frame.0==0 || frame.0&!ADDRESS_MASK!=0 || frame.0>=BASE{return Err(Error::BadFrame);}
        unsafe {
            let slot=addr_of_mut!(heimdall_window_pt).cast::<u64>().add(index);
            if read_volatile(slot)&PRESENT!=0{return Err(Error::Occupied);}
            write_volatile(slot,frame.0|PRESENT|NX|if writable{WRITABLE}else{0});
            asm!("invlpg [{}]",in(reg)address,options(nostack,preserves_flags));
        }
        Ok(address)
    }
    pub fn translate(&self,index:usize)->Result<Frame,Error>{
        Self::address(index)?;
        // SAFETY: Window owns the reserved page-table window on this CPU.
        let entry=unsafe{read_volatile(addr_of_mut!(heimdall_window_pt).cast::<u64>().add(index))};
        if entry&PRESENT==0{return Err(Error::Missing);}
        Ok(Frame(entry&ADDRESS_MASK))
    }
    /// SAFETY: no outstanding access through this mapping may remain.
    pub unsafe fn unmap(&mut self,index:usize)->Result<Frame,Error>{
        let address=Self::address(index)?;
        let frame=self.translate(index)?;
        unsafe{
            write_volatile(addr_of_mut!(heimdall_window_pt).cast::<u64>().add(index),0);
            asm!("invlpg [{}]",in(reg)address,options(nostack,preserves_flags));
        }
        Ok(frame)
    }
}
/// Exercises a real virtual alias, then removes it before the physical frame is released.
/// SAFETY: frame must be exclusively owned, identity mapped, and writable.
pub unsafe fn probe(frame:Frame)->Result<(),Error>{
    let mut mapper=unsafe{Window::initialize()?};
    let address=unsafe{mapper.map(0,frame,true)?};
    let direct=frame.0 as *mut u64;
    let alias=address as *mut u64;
    let valid=unsafe{
        write_volatile(direct,0x5645595241504147);
        let first=read_volatile(alias)==0x5645595241504147;
        write_volatile(alias,0x123456789abcdef0);
        first && read_volatile(direct)==0x123456789abcdef0
    };
    let translated=mapper.translate(0)==Ok(frame);
    let unmapped=unsafe{mapper.unmap(0)?}==frame;
    if !valid||!translated||!unmapped||mapper.translate(0)!=Err(Error::Missing){return Err(Error::Missing);}
    let readonly=unsafe{mapper.map(0,frame,false)?};
    let flags=unsafe{read_volatile(addr_of_mut!(heimdall_window_pt).cast::<u64>())};
    let valid=flags&(PRESENT|WRITABLE|NX)==(PRESENT|NX)&&unsafe{read_volatile(readonly as *const u64)}==0x123456789abcdef0;
    unsafe{mapper.unmap(0)?;}
    if valid{Ok(())}else{Err(Error::Protection)}
}
