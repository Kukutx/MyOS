//! Bounded independent x86_64 page-table roots on the bootstrap CPU.
//! Shared supervisor-only kernel mappings remain visible in every root.
//! Private leaves are owned by this object until cleared and returned.
use core::{arch::asm,ptr::{addr_of_mut,read_volatile,write_volatile,write_bytes}};
use heimdall_memory::{PAGE_SIZE,Frame,pool::{Allocation,FramePool}};
const BASE:u64=2<<30;
const IDENTITY_END:u64=1<<30;
const ENTRIES:usize=512;
const PRIVATE_PAGES:usize=8;
const PRESENT:u64=1;
const WRITE:u64=2;
const USER:u64=4;
const NX:u64=1<<63;
const ADDRESS_MASK:u64=0x000f_ffff_ffff_f000;
extern "C"{static mut heimdall_pdpt:[u64;ENTRIES];}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Memory,ForeignPool,BadFrame,InvalidIndex,Occupied,Missing,Active,Busy,InvalidRoot,Probe}
fn cr3()->u64{
    let value:u64;
    unsafe{asm!("mov {}, cr3",out(reg)value,options(nostack,preserves_flags));}
    value
}
/// SAFETY: the target root maps the executing code, stack and all live kernel data.
unsafe fn set_cr3(root:u64){
    unsafe{asm!("mov cr3, {}",in(reg)root,options(nostack,preserves_flags));}
}
struct Restore(u64);
impl Drop for Restore{fn drop(&mut self){unsafe{set_cr3(self.0);}}}
fn valid_frame(frame:Frame)->bool{
    frame.0!=0&&frame.0<IDENTITY_END&&frame.0%PAGE_SIZE==0
}
fn page<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<Allocation,Error>{
    let allocation=pool.allocate().map_err(|_|Error::Memory)?;
    if !valid_frame(allocation.frame()){
        pool.release(&allocation).map_err(|_|Error::Memory)?;
        return Err(Error::BadFrame);
    }
    Ok(allocation)
}
/// SAFETY: the live frame is exclusively owned and writable in the identity map.
unsafe fn zero(frame:Frame){
    unsafe{write_bytes(frame.0 as *mut u8,0,PAGE_SIZE as usize);}
}
/// SAFETY: table is a live identity-mapped page table and index is in bounds.
unsafe fn put(table:Frame,index:usize,value:u64){
    unsafe{write_volatile((table.0 as *mut u64).add(index),value);}
}
/// SAFETY: table is a live identity-mapped page table and index is in bounds.
unsafe fn get(table:Frame,index:usize)->u64{
    unsafe{read_volatile((table.0 as *const u64).add(index))}
}
struct Space{
    tables:Option<[Allocation;4]>,
    leaves:[Option<Allocation>;PRIVATE_PAGES],
}
impl Space{
    /// SAFETY: the caller owns the boot CPU, interrupts remain disabled,
    /// and pool frames are exclusive writable pages in the identity map.
    unsafe fn new<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<Self,Error>{
        let shared=addr_of_mut!(heimdall_pdpt).cast::<u64>();
        let kernel=unsafe{read_volatile(shared)};
        let window=unsafe{read_volatile(shared.add(1))};
        let cr4:u64;
        unsafe{asm!("mov {}, cr4",out(reg)cr4,options(nostack,preserves_flags));}
        // No PCID or five-level paging in this reference implementation.
        if kernel&PRESENT==0||window&PRESENT==0||cr4&((1<<17)|(1<<12))!=0{return Err(Error::InvalidRoot);}
        let mut slots:[Option<Allocation>;4]=[const{None};4];
        for i in 0..slots.len(){
            match page(pool){
                Ok(a)=>slots[i]=Some(a),
                Err(e)=>{
                    for a in slots.iter().flatten(){pool.release(a).map_err(|_|Error::Memory)?;}
                    return Err(e);
                }
            }
        }
        let tables=slots.map(|a|a.expect("all table allocations succeeded"));
        let [root,pdpt,pd,pt]=tables.each_ref().map(Allocation::frame);
        unsafe{
            for table in [root,pdpt,pd,pt]{zero(table);}
            put(root,0,pdpt.0|PRESENT|WRITE|USER);
            put(pdpt,0,kernel);put(pdpt,1,window);
            put(pdpt,2,pd.0|PRESENT|WRITE|USER);
            put(pd,0,pt.0|PRESENT|WRITE|USER);
        }
        Ok(Self{tables:Some(tables),leaves:[const{None};PRIVATE_PAGES]})
    }
    fn tables(&self)->Result<&[Allocation;4],Error>{self.tables.as_ref().ok_or(Error::InvalidRoot)}
    fn root(&self)->Result<Frame,Error>{Ok(self.tables()?[0].frame())}
    fn checked<const R:usize,const A:usize>(&self,pool:&FramePool<R,A>)->Result<(),Error>{
        if self.tables()?.iter().any(|a|!pool.owns(a)){return Err(Error::ForeignPool);}
        if cr3()&ADDRESS_MASK==self.root()?.0{return Err(Error::Active);}
        Ok(())
    }
    fn map<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>,index:usize,writable:bool)->Result<u64,Error>{
        self.map_flags(pool,index,NX|if writable{WRITE}else{0})
    }
    fn map_flags<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>,index:usize,flags:u64)->Result<u64,Error>{
        self.checked(pool)?;
        // Enforce W^X even for private user leaves.
        if flags&WRITE!=0&&flags&NX==0{return Err(Error::InvalidRoot);}
        let pt=self.tables()?[3].frame();
        let slot=self.leaves.get_mut(index).ok_or(Error::InvalidIndex)?;
        if slot.is_some(){return Err(Error::Occupied);}
        let allocation=page(pool)?;
        let frame=allocation.frame();
        unsafe{zero(frame);put(pt,index,frame.0|PRESENT|flags);}
        *slot=Some(allocation);
        Ok(BASE+index as u64*PAGE_SIZE)
    }
    fn unmap<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>,index:usize)->Result<(),Error>{
        self.checked(pool)?;
        let pt=self.tables()?[3].frame();
        let slot=self.leaves.get_mut(index).ok_or(Error::InvalidIndex)?;
        let allocation=slot.as_ref().ok_or(Error::Missing)?;
        if !pool.owns(allocation){return Err(Error::ForeignPool);}
        // Inactive root, PCID disabled, and no global private leaves.
        unsafe{put(pt,index,0);}
        pool.release(allocation).map_err(|_|Error::Memory)?;
        *slot=None;Ok(())
    }
    /// SAFETY: callback must not switch CPUs or roots, enable interrupts,
    /// or let pointers into the private window escape this activation.
    unsafe fn with_active<T>(&self,f:impl FnOnce()->T)->Result<T,Error>{
        let root=self.root()?;
        let previous=cr3();
        unsafe{set_cr3(root.0);}
        let _restore=Restore(previous);
        Ok(f())
    }
    fn destroy<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>)->Result<(),Error>{
        self.checked(pool)?;
        if self.leaves.iter().any(Option::is_some){return Err(Error::Busy);}
        let tables=self.tables.take().ok_or(Error::InvalidRoot)?;
        for allocation in &tables{pool.release(allocation).map_err(|_|Error::Memory)?;}
        Ok(())
    }
}
/// SAFETY: bootstrap CPU, interrupts disabled, initialized identity map and
/// alias window; pool owns only usable, writable, identity-mapped frames.
pub unsafe fn probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<(),Error>{
    let before=pool.available();let outstanding=pool.outstanding();let boot=cr3();
    let mut a=unsafe{Space::new(pool)?};
    let mut b=unsafe{Space::new(pool)?};
    let av=a.map(pool,0,true)?;let bv=b.map(pool,0,true)?;
    let readonly=b.map(pool,1,false)?;
    if av!=bv||av!=BASE||readonly!=BASE+PAGE_SIZE||
        a.map(pool,0,true)!=Err(Error::Occupied)||a.destroy(pool)!=Err(Error::Busy)||
        a.unmap(pool,1)!=Err(Error::Missing){return Err(Error::Probe);}
    let a_frame=a.leaves[0].as_ref().ok_or(Error::Probe)?.frame();
    let b_frame=b.leaves[0].as_ref().ok_or(Error::Probe)?.frame();
    if a_frame==b_frame||a.root()?==b.root()?{return Err(Error::Probe);}
    let readonly_pte=unsafe{get(b.tables()?[3].frame(),1)};
    if readonly_pte&(PRESENT|WRITE|NX)!=(PRESENT|NX){return Err(Error::Probe);}
    let av=av as *mut u64;let bv=bv as *mut u64;
    let initial_a=unsafe{a.with_active(||{let old=read_volatile(av);write_volatile(av,0x11223344);old})?};
    let initial_b=unsafe{b.with_active(||{let old=read_volatile(bv);write_volatile(bv,0x55667788);old})?};
    let again_a=unsafe{a.with_active(||read_volatile(av))?};
    let again_b=unsafe{b.with_active(||read_volatile(bv))?};
    if cr3()!=boot||initial_a!=0||initial_b!=0||again_a!=0x11223344||again_b!=0x55667788{return Err(Error::Probe);}
    a.unmap(pool,0)?;b.unmap(pool,0)?;b.unmap(pool,1)?;
    a.destroy(pool)?;b.destroy(pool)?;
    if cr3()!=boot||pool.available()!=before||pool.outstanding()!=outstanding{return Err(Error::Probe);}
    Ok(())
}

/// SAFETY: initialized user gates/TSS; bootstrap CPU; writable identity pool;
/// interrupts disabled. Executes only fixed test programs, not arbitrary binaries.
pub unsafe fn user_probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<(),Error>{
    use crate::user::Exit;
    let before=pool.available();let live=pool.outstanding();let boot=cr3();
    let mut space=unsafe{Space::new(pool)?};
    let checked=(||->Result<(),Error>{
        let code=space.map_flags(pool,0,USER)?;
        // Page 1 remains absent as a stack guard.
        let stack=space.map_flags(pool,2,USER|WRITE|NX)?;
        let top=stack+PAGE_SIZE;
        let frame=space.leaves[0].as_ref().ok_or(Error::Probe)?.frame();
        let run=|bytes:&[u8],timer:bool|->Result<Exit,Error>{
            // The root is inactive. Only the supervisor identity alias writes
            // the trusted test code; the user mapping itself is read/execute.
            unsafe{
                zero(frame);
                core::ptr::copy_nonoverlapping(bytes.as_ptr(),frame.0 as *mut u8,bytes.len());
                space.with_active(||crate::user::run(code,top,timer))
            }
        };
        // mov eax,0x12345678; push rax; pop rax; int 0x80
        if run(&[0xb8,0x78,0x56,0x34,0x12,0x50,0x58,0xcd,0x80],false)?!=
            (Exit{kind:0,value:0x12345678,error:0}){return Err(Error::Probe);}
        // A supervisor mapping exists, but ring 3 cannot read it.
        let e=run(&[0x48,0xa1,0,0,0x10,0,0,0,0,0,0xcd,0x80],false)?;
        if e.kind!=1||e.value!=0x100000||e.error&7!=5{return Err(Error::Probe);}
        // movabs rax,code; mov byte [rax],0x90
        let mut write=[0x48,0xb8,0,0,0,0,0,0,0,0,0xc6,0,0x90,0xcd,0x80];
        write[2..10].copy_from_slice(&code.to_le_bytes());
        let e=run(&write,false)?;
        if e.kind!=1||e.value!=code||e.error&7!=7{return Err(Error::Probe);}
        // Jump into a present, writable but NX user stack page.
        let mut jump=[0x48,0xb8,0,0,0,0,0,0,0,0,0xff,0xe0];
        jump[2..10].copy_from_slice(&stack.to_le_bytes());
        let e=run(&jump,false)?;
        if e.kind!=1||e.value!=stack||e.error&0x15!=0x15{return Err(Error::Probe);}
        // The guard is nonpresent, even for an otherwise valid user access.
        let mut read=[0x48,0xa1,0,0,0,0,0,0,0,0,0xcd,0x80];
        read[2..10].copy_from_slice(&(code+PAGE_SIZE).to_le_bytes());
        let e=run(&read,false)?;
        if e.kind!=1||e.value!=code+PAGE_SIZE||e.error&7!=4{return Err(Error::Probe);}
        // CLI is privileged; recover a user general-protection fault.
        if run(&[0xfa,0xcd,0x80],false)?.kind!=2{return Err(Error::Probe);}
        // A real timer IRQ terminates a noncooperative ring-3 loop.
        if run(&[0xeb,0xfe],true)?.kind!=3{return Err(Error::Probe);}
        // Another invocation must succeed after every fault and interrupt.
        if run(&[0xb8,42,0,0,0,0xcd,0x80],false)?.value!=42{return Err(Error::Probe);}
        Ok(())
    })();
    for index in 0..PRIVATE_PAGES{if space.leaves[index].is_some(){space.unmap(pool,index)?;}}
    space.destroy(pool)?;
    if cr3()!=boot||pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked
}
