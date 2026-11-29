//! Bounded independent x86_64 page-table roots on the bootstrap CPU.
//! Shared supervisor-only kernel mappings remain visible in every root.
//! Private leaves are owned by this object until cleared and returned.
use core::{arch::asm,ptr::{addr_of_mut,read_volatile,write_volatile,write_bytes}};
use heimdall_memory::{PAGE_SIZE,Frame,pool::{Allocation,FramePool}};
const BASE:u64=2<<30;
const IDENTITY_END:u64=1<<30;
const ENTRIES:usize=512;
const PRIVATE_PAGES:usize=ENTRIES*ENTRIES;
const PRESENT:u64=1;
const WRITE:u64=2;
const USER:u64=4;
const NX:u64=1<<63;
const ADDRESS_MASK:u64=0x000f_ffff_ffff_f000;
extern "C"{static mut heimdall_pdpt:[u64;ENTRIES];}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Memory,ForeignPool,BadFrame,InvalidIndex,Capacity,Occupied,Missing,Active,Busy,InvalidRoot,Probe}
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
struct Table{index:usize,allocation:Allocation,live:usize}
struct Leaf{index:usize,allocation:Allocation}
/// Sparse ownership records are bounded independently of virtual geometry.
/// A 1 GiB window uses a private directory and on-demand 4 KiB leaf tables.
struct AddressSpace<const T:usize,const L:usize>{
    roots:Option<[Allocation;3]>,
    tables:[Option<Table>;T],
    leaves:[Option<Leaf>;L],
}
type Space=AddressSpace<16,32>;
impl<const T:usize,const L:usize> AddressSpace<T,L>{
    /// SAFETY: boot CPU, interrupts disabled, exclusive identity-mapped pool.
    unsafe fn new<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<Self,Error>{
        let shared=addr_of_mut!(heimdall_pdpt).cast::<u64>();
        let kernel=unsafe{read_volatile(shared)};
        let window=unsafe{read_volatile(shared.add(1))};
        let cr4:u64;
        unsafe{asm!("mov {}, cr4",out(reg)cr4,options(nostack,preserves_flags));}
        if kernel&PRESENT==0||window&PRESENT==0||cr4&((1<<17)|(1<<12))!=0{return Err(Error::InvalidRoot);}
        let mut slots:[Option<Allocation>;3]=[const{None};3];
        for i in 0..slots.len(){
            match page(pool){
                Ok(a)=>slots[i]=Some(a),
                Err(e)=>{
                    for a in slots.iter().flatten(){pool.release(a).map_err(|_|Error::Memory)?;}
                    return Err(e);
                }
            }
        }
        let roots=slots.map(|a|a.expect("all root allocations succeeded"));
        let [root,pdpt,pd]=roots.each_ref().map(Allocation::frame);
        unsafe{
            for table in [root,pdpt,pd]{zero(table);}
            put(root,0,pdpt.0|PRESENT|WRITE|USER);
            put(pdpt,0,kernel);put(pdpt,1,window);
            put(pdpt,2,pd.0|PRESENT|WRITE|USER);
        }
        Ok(Self{roots:Some(roots),tables:[const{None};T],leaves:[const{None};L]})
    }
    fn roots(&self)->Result<&[Allocation;3],Error>{self.roots.as_ref().ok_or(Error::InvalidRoot)}
    fn root(&self)->Result<Frame,Error>{Ok(self.roots()?[0].frame())}
    fn checked<const R:usize,const A:usize>(&self,pool:&FramePool<R,A>)->Result<(),Error>{
        if self.roots()?.iter().any(|a|!pool.owns(a)){return Err(Error::ForeignPool);}
        if cr3()&ADDRESS_MASK==self.root()?.0{return Err(Error::Active);}
        Ok(())
    }
    fn leaf_slot(&self,index:usize)->Option<usize>{self.leaves.iter().position(|l|l.as_ref().is_some_and(|l|l.index==index))}
    fn table_slot(&self,index:usize)->Option<usize>{self.tables.iter().position(|t|t.as_ref().is_some_and(|t|t.index==index))}
    fn leaf_frame(&self,index:usize)->Result<Frame,Error>{
        self.leaf_slot(index).and_then(|i|self.leaves[i].as_ref()).map(|l|l.allocation.frame()).ok_or(Error::Missing)
    }
    fn pte(&self,index:usize)->Result<u64,Error>{
        if index>=PRIVATE_PAGES{return Err(Error::InvalidIndex);}
        let table=self.table_slot(index/ENTRIES).and_then(|i|self.tables[i].as_ref()).ok_or(Error::Missing)?;
        Ok(unsafe{get(table.allocation.frame(),index%ENTRIES)})
    }
    fn map<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>,index:usize,writable:bool)->Result<u64,Error>{
        self.map_flags(pool,index,NX|if writable{WRITE}else{0})
    }
    fn map_flags<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>,index:usize,flags:u64)->Result<u64,Error>{
        self.checked(pool)?;
        if index>=PRIVATE_PAGES{return Err(Error::InvalidIndex);}
        if flags&!(WRITE|USER|NX)!=0||flags&WRITE!=0&&flags&NX==0{return Err(Error::InvalidRoot);}
        if self.leaf_slot(index).is_some(){return Err(Error::Occupied);}
        let leaf_slot=self.leaves.iter().position(Option::is_none).ok_or(Error::Capacity)?;
        let directory=self.roots()?[2].frame();
        let table_index=index/ENTRIES;
        let offset=index%ENTRIES;
        if let Some(slot)=self.table_slot(table_index){
            let table=self.tables[slot].as_mut().ok_or(Error::InvalidRoot)?;
            if !pool.owns(&table.allocation){return Err(Error::ForeignPool);}
            let pt=table.allocation.frame();
            if unsafe{get(pt,offset)}&PRESENT!=0{return Err(Error::InvalidRoot);}
            let allocation=page(pool)?;
            unsafe{zero(allocation.frame());put(pt,offset,allocation.frame().0|PRESENT|flags);}
            table.live+=1;
            self.leaves[leaf_slot]=Some(Leaf{index,allocation});
        }else{
            let slot=self.tables.iter().position(Option::is_none).ok_or(Error::Capacity)?;
            if unsafe{get(directory,table_index)}&PRESENT!=0{return Err(Error::InvalidRoot);}
            let table=page(pool)?;
            let allocation=match page(pool){
                Ok(a)=>a,Err(e)=>{pool.release(&table).map_err(|_|Error::Memory)?;return Err(e);}
            };
            let pt=table.frame();
            unsafe{
                zero(pt);zero(allocation.frame());
                put(pt,offset,allocation.frame().0|PRESENT|flags);
                // Publish the directory entry only after both allocations succeed.
                put(directory,table_index,pt.0|PRESENT|WRITE|USER);
            }
            self.tables[slot]=Some(Table{index:table_index,allocation:table,live:1});
            self.leaves[leaf_slot]=Some(Leaf{index,allocation});
        }
        Ok(BASE+index as u64*PAGE_SIZE)
    }
    fn unmap<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>,index:usize)->Result<(),Error>{
        self.checked(pool)?;
        if index>=PRIVATE_PAGES{return Err(Error::InvalidIndex);}
        let leaf_slot=self.leaf_slot(index).ok_or(Error::Missing)?;
        let slot=self.table_slot(index/ENTRIES).ok_or(Error::InvalidRoot)?;
        let directory=self.roots()?[2].frame();
        let table=self.tables[slot].as_mut().ok_or(Error::InvalidRoot)?;
        let leaf=self.leaves[leaf_slot].as_ref().ok_or(Error::Missing)?;
        if !pool.owns(&table.allocation)||!pool.owns(&leaf.allocation){return Err(Error::ForeignPool);}
        let pt=table.allocation.frame();
        let entry=unsafe{get(pt,index%ENTRIES)};
        if entry&PRESENT==0||entry&ADDRESS_MASK!=leaf.allocation.frame().0||table.live==0{return Err(Error::InvalidRoot);}
        // Inactive root, PCID disabled, and no global private leaves.
        unsafe{put(pt,index%ENTRIES,0);}
        pool.release(&leaf.allocation).map_err(|_|Error::Memory)?;
        self.leaves[leaf_slot]=None;
        table.live-=1;
        if table.live==0{
            unsafe{put(directory,index/ENTRIES,0);}
            pool.release(&table.allocation).map_err(|_|Error::Memory)?;
            self.tables[slot]=None;
        }
        Ok(())
    }
    /// SAFETY: callback must not switch CPUs/roots or let pointers into the
    /// private window escape. Interrupts may run only through the controlled
    /// user-entry boundary that returns with interrupts disabled.
    unsafe fn with_active<V>(&self,f:impl FnOnce()->V)->Result<V,Error>{
        let root=self.root()?;let previous=cr3();
        unsafe{set_cr3(root.0);}
        let _restore=Restore(previous);Ok(f())
    }
    fn destroy<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>)->Result<(),Error>{
        self.checked(pool)?;
        if self.leaves.iter().any(Option::is_some)||self.tables.iter().any(Option::is_some){return Err(Error::Busy);}
        let roots=self.roots.take().ok_or(Error::InvalidRoot)?;
        for allocation in &roots{pool.release(allocation).map_err(|_|Error::Memory)?;}
        Ok(())
    }
    fn clear<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>)->Result<(),Error>{
        for i in 0..L{
            if let Some(index)=self.leaves[i].as_ref().map(|l|l.index){self.unmap(pool,index)?;}
        }
        self.destroy(pool)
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
    let a_frame=a.leaf_frame(0)?;
    let b_frame=b.leaf_frame(0)?;
    if a_frame==b_frame||a.root()?==b.root()?{return Err(Error::Probe);}
    let readonly_pte=b.pte(1)?;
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
        let frame=space.leaf_frame(0)?;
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
        if run(&[0x0f,0x0b],false)?!=(Exit{kind:4,value:6,error:0}){return Err(Error::Probe);}
        // x87 FNINIT must trap instead of exposing previous task FPU state.
        if run(&[0xdb,0xe3,0xcd,0x80],false)?!=(Exit{kind:4,value:7,error:0}){return Err(Error::Probe);}
        // A real timer IRQ suspends a noncooperative ring-3 loop.
        if run(&[0xeb,0xfe],true)?.kind!=3{return Err(Error::Probe);}
        // Another invocation must succeed after every fault and interrupt.
        if run(&[0xb8,42,0,0,0,0xcd,0x80],false)?.value!=42{return Err(Error::Probe);}
        Ok(())
    })();
    space.clear(pool)?;
    if cr3()!=boot||pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked
}

/// SAFETY: same as user_probe. Exercises two isolated, noncooperative user
/// loops with actual timer interrupts and full integer-context restoration.
pub unsafe fn preemption_probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<(),Error>{
    use heimdall_scheduler::{TaskId,lifecycle::{Scheduler,RoundRobin}};
    let before=pool.available();let live=pool.outstanding();let boot=cr3();
    let mut a=unsafe{Space::new(pool)?};
    let mut b=match unsafe{Space::new(pool)}{
        Ok(b)=>b,Err(e)=>{a.destroy(pool)?;return Err(e);}
    };
    let checked=(||->Result<(),Error>{
        let mut contexts=[crate::user::Context::new(BASE,BASE+3*PAGE_SIZE),crate::user::Context::new(BASE,BASE+3*PAGE_SIZE)];
        let initials=[100u64,1u64<<60];
        for (i,space) in [&mut a,&mut b].into_iter().enumerate(){
            space.map_flags(pool,0,USER)?;
            space.map_flags(pool,2,USER|WRITE|NX)?;
            space.map_flags(pool,3,USER|WRITE|NX)?;
            let code=space.leaf_frame(0)?;
            let data=space.leaf_frame(3)?;
            // inc rax; mov [rbx],rax; jmp back. No cooperative yield.
            let bytes=[0x48u8,0xff,0xc0,0x48,0x89,0x03,0xeb,0xf8];
            unsafe{
                core::ptr::copy_nonoverlapping(bytes.as_ptr(),code.0 as *mut u8,bytes.len());
                write_volatile(data.0 as *mut u64,initials[i]);
            }
            for (j,reg) in contexts[i].regs.iter_mut().enumerate(){*reg=0x1234_5678_0000_0000+(i*32+j) as u64;}
            contexts[i].regs[13]=BASE+3*PAGE_SIZE; // rbx
            contexts[i].regs[14]=initials[i]; // rax
        }
        let expected=[contexts[0].regs,contexts[1].regs];
        let mut scheduler=Scheduler::<_,2>::new(RoundRobin::default());
        scheduler.spawn(TaskId(1)).map_err(|_|Error::Probe)?;
        scheduler.spawn(TaskId(2)).map_err(|_|Error::Probe)?;
        for round in 0..6{
            let i=round%2;
            if scheduler.dispatch()!=Ok(Some(TaskId(i as u64+1))){return Err(Error::Probe);}
            let space=if i==0{&a}else{&b};
            let previous=contexts[i].regs[14];
            let exit=unsafe{space.with_active(||contexts[i].resume(true))?};
            if exit.kind!=3||contexts[i].regs[..14]!=expected[i][..14]||
                contexts[i].regs[14]<previous{return Err(Error::Probe);}
            let data=space.leaf_frame(3)?;
            let observed=unsafe{read_volatile(data.0 as *const u64)};
            let actual=contexts[i].regs[14];
            if observed!=actual&&observed.checked_add(1)!=Some(actual){return Err(Error::Probe);}
            if cr3()!=boot||scheduler.yield_current()!=Ok(TaskId(i as u64+1)){return Err(Error::Probe);}
        }
        for i in 0..2{
            if contexts[i].regs[14]<=initials[i]||scheduler.dispatch()!=Ok(Some(TaskId(i as u64+1))){return Err(Error::Probe);}
            let space=if i==0{&a}else{&b};
            let code=space.leaf_frame(0)?;
            // Replace the trusted test loop by an exit gate, keeping registers.
            unsafe{core::ptr::copy_nonoverlapping([0xcdu8,0x80].as_ptr(),code.0 as *mut u8,2);}
            contexts[i].rip=BASE;
            let exit=unsafe{space.with_active(||contexts[i].resume(false))?};
            if exit.kind!=0||exit.value!=contexts[i].regs[14]||
                scheduler.exit_current()!=Ok(TaskId(i as u64+1)){return Err(Error::Probe);}
            scheduler.reap(TaskId(i as u64+1)).map_err(|_|Error::Probe)?;
        }
        if scheduler.dispatch()!=Ok(None){return Err(Error::Probe);}
        Ok(())
    })();
    for space in [&mut a,&mut b]{
        space.clear(pool)?;
    }
    if cr3()!=boot||pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked
}

/// SAFETY: same ownership and CPU contract as probe.
pub unsafe fn sparse_probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<(),Error>{
    let before=pool.available();let live=pool.outstanding();let boot=cr3();
    let mut space=unsafe{AddressSpace::<3,5>::new(pool)?};
    let checked=(||->Result<(),Error>{
        let indices=[0,511,512,PRIVATE_PAGES-1];
        for (i,index) in indices.into_iter().enumerate(){
            let address=space.map(pool,index,true)?;
            if address!=BASE+index as u64*PAGE_SIZE{return Err(Error::Probe);}
            unsafe{space.with_active(||write_volatile(address as *mut u64,0x1234+i as u64))?;}
        }
        let mapped=pool.outstanding();
        if mapped!=live+3+3+4||space.map(pool,1024,true)!=Err(Error::Capacity)||
            space.map(pool,PRIVATE_PAGES,true)!=Err(Error::InvalidIndex)||pool.outstanding()!=mapped{return Err(Error::Probe);}
        for (i,index) in indices.into_iter().enumerate(){
            let value=unsafe{space.with_active(||read_volatile((BASE+index as u64*PAGE_SIZE) as *const u64))?};
            if value!=0x1234+i as u64{return Err(Error::Probe);}
        }
        space.map(pool,1,true)?;
        if space.map(pool,2,true)!=Err(Error::Capacity){return Err(Error::Probe);}
        let full=pool.outstanding();
        space.unmap(pool,512)?;
        // Last leaf removed: both the data page and its empty table return.
        if pool.outstanding()+2!=full||space.pte(512)!=Err(Error::Missing){return Err(Error::Probe);}
        let mut held:[Option<Allocation>;A]=[const{None};A];
        let attempt=(||->Result<(),Error>{
            // Leave exactly one tracking slot: a fresh table can be allocated,
            // but its leaf cannot. No directory entry or token may leak.
            let count=A.checked_sub(pool.outstanding()+1).ok_or(Error::Memory)?;
            for item in &mut held[..count]{*item=Some(page(pool)?);}
            let before=pool.available();let live=pool.outstanding();
            if space.map(pool,1024,true)!=Err(Error::Memory)||pool.available()!=before||
                pool.outstanding()!=live||space.pte(1024)!=Err(Error::Missing){return Err(Error::Probe);}
            Ok(())
        })();
        for token in held.iter().flatten(){pool.release(token).map_err(|_|Error::Memory)?;}
        attempt?;
        let address=space.map(pool,1024,true)?;
        if unsafe{space.with_active(||read_volatile(address as *const u64))?}!=0{return Err(Error::Probe);}
        Ok(())
    })();
    space.clear(pool)?;
    if cr3()!=boot||pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked
}
