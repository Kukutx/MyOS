//! Single-CPU x86_64 mapper for a reserved 2 MiB virtual window.
//! Physical frames must be exclusively owned and remain live until unmapped.
use core::{arch::asm, ptr::{addr_of_mut, read_volatile, write_volatile}};
use veyraos_memory::{Frame, PAGE_SIZE};
const BASE:u64=1<<30;
const PAGES:usize=512;
const PRESENT:u64=1;
const WRITABLE:u64=2;
const ADDRESS_MASK:u64=0x000f_ffff_ffff_f000;
extern "C" { static mut veyraos_pdpt:[u64;PAGES]; static mut veyraos_window_pd:[u64;PAGES]; static mut veyraos_window_pt:[u64;PAGES]; }
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error { BadIndex, BadFrame, Occupied, Missing, AlreadyInitialized }
pub struct Window { _private: () }
impl Window {
    /// SAFETY: call once with interrupts disabled, on the boot CPU. The
    /// bootstrap's identity map must still be active and these tables reserved.
    pub unsafe fn initialize()->Result<Self,Error>{
        let pdpt=addr_of_mut!(veyraos_pdpt).cast::<u64>();
        let pd=addr_of_mut!(veyraos_window_pd).cast::<u64>();
        let pt=addr_of_mut!(veyraos_window_pt).cast::<u64>();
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
            let slot=addr_of_mut!(veyraos_window_pt).cast::<u64>().add(index);
            if read_volatile(slot)&PRESENT!=0{return Err(Error::Occupied);}
            write_volatile(slot,frame.0|PRESENT|if writable{WRITABLE}else{0});
            asm!("invlpg [{}]",in(reg)address,options(nostack,preserves_flags));
        }
        Ok(address)
    }
    pub fn translate(&self,index:usize)->Result<Frame,Error>{
        Self::address(index)?;
        // SAFETY: Window owns the reserved page-table window on this CPU.
        let entry=unsafe{read_volatile(addr_of_mut!(veyraos_window_pt).cast::<u64>().add(index))};
        if entry&PRESENT==0{return Err(Error::Missing);}
        Ok(Frame(entry&ADDRESS_MASK))
    }
    /// SAFETY: no outstanding access through this mapping may remain.
    pub unsafe fn unmap(&mut self,index:usize)->Result<Frame,Error>{
        let address=Self::address(index)?;
        let frame=self.translate(index)?;
        unsafe{
            write_volatile(addr_of_mut!(veyraos_window_pt).cast::<u64>().add(index),0);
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
        write_volatile(direct,0x4d594f5350414745);
        let first=read_volatile(alias)==0x4d594f5350414745;
        write_volatile(alias,0x123456789abcdef0);
        first && read_volatile(direct)==0x123456789abcdef0
    };
    let translated=mapper.translate(0)==Ok(frame);
    let unmapped=unsafe{mapper.unmap(0)?}==frame;
    if valid && translated && unmapped && mapper.translate(0)==Err(Error::Missing){Ok(())}else{Err(Error::Missing)}
}
