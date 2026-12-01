//! Bounded independent x86_64 page-table roots on the bootstrap CPU.
//! Shared supervisor-only kernel mappings remain visible in every root.
//! Private leaves are owned by this object until cleared and returned.
use core::{arch::asm,ptr::{addr_of_mut,read_volatile,write_volatile,write_bytes}};
use heimdall_memory::{PAGE_SIZE,Frame,pool::{Allocation,FramePool}};
const BASE:u64=2<<30;
const IDENTITY_END:u64=1<<30;
const ENTRIES:usize=512;
const PRIVATE_PAGES:usize=ENTRIES*ENTRIES;
const STACK_PAGES:usize=4;
const STACK_GUARD:usize=PRIVATE_PAGES-STACK_PAGES-1;
const PRESENT:u64=1;
const WRITE:u64=2;
const USER:u64=4;
const NX:u64=1<<63;
const ADDRESS_MASK:u64=0x000f_ffff_ffff_f000;
extern "C"{static mut heimdall_pdpt:[u64;ENTRIES];}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Memory,ForeignPool,BadFrame,InvalidIndex,Capacity,Occupied,Missing,Active,Busy,InvalidRoot,Executable,UserRange,Probe}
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
/// Acquire a page group before publishing any page-table entries.
/// A non-identity-mapped frame rejects the whole group.
fn pages<const N:usize,const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<[Allocation;N],Error>{
    let group=pool.allocate_batch::<N>().map_err(|_|Error::Memory)?;
    if group.iter().any(|a|!valid_frame(a.frame())){
        let mut tokens=group.each_ref();tokens.reverse();
        pool.release_batch(&tokens).map_err(|_|Error::Memory)?;
        return Err(Error::BadFrame);
    }
    Ok(group)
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
struct Leaf{index:usize,allocation:Allocation,anonymous:bool}
/// Sparse ownership records are bounded independently of virtual geometry.
/// A 1 GiB window uses a private directory and on-demand 4 KiB leaf tables.
pub(crate) struct AddressSpace<const T:usize,const L:usize>{
    roots:Option<[Allocation;3]>,
    tables:[Option<Table>;T],
    leaves:[Option<Leaf>;L],
    frames:usize,frame_limit:usize,
}
const SPACE_TABLES:usize=16;
const SPACE_LEAVES:usize=32;
pub(crate) type Space=AddressSpace<SPACE_TABLES,SPACE_LEAVES>;
impl<const T:usize,const L:usize> AddressSpace<T,L>{
    /// SAFETY: boot CPU, interrupts disabled, exclusive identity-mapped pool.
    unsafe fn new<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<Self,Error>{
        unsafe{Self::new_limited(pool,usize::MAX)}
    }
    unsafe fn new_limited<const R:usize,const A:usize>(pool:&mut FramePool<R,A>,frame_limit:usize)->Result<Self,Error>{
        if frame_limit<3{return Err(Error::Capacity);}
        let shared=addr_of_mut!(heimdall_pdpt).cast::<u64>();
        let kernel=unsafe{read_volatile(shared)};
        let window=unsafe{read_volatile(shared.add(1))};
        let cr4:u64;
        unsafe{asm!("mov {}, cr4",out(reg)cr4,options(nostack,preserves_flags));}
        if kernel&PRESENT==0||window&PRESENT==0||cr4&((1<<17)|(1<<12))!=0{return Err(Error::InvalidRoot);}
        let roots=pages::<3,R,A>(pool)?;
        let [root,pdpt,pd]=roots.each_ref().map(Allocation::frame);
        unsafe{
            for table in [root,pdpt,pd]{zero(table);}
            put(root,0,pdpt.0|PRESENT|WRITE|USER);
            put(pdpt,0,kernel);put(pdpt,1,window);
            put(pdpt,2,pd.0|PRESENT|WRITE|USER);
        }
        Ok(Self{roots:Some(roots),tables:[const{None};T],leaves:[const{None};L],frames:3,frame_limit})
    }
    fn roots(&self)->Result<&[Allocation;3],Error>{self.roots.as_ref().ok_or(Error::InvalidRoot)}
    fn root(&self)->Result<Frame,Error>{Ok(self.roots()?[0].frame())}
    fn checked<const R:usize,const A:usize>(&self,pool:&FramePool<R,A>)->Result<(),Error>{
        if self.roots()?.iter().any(|a|!pool.owns(a)){return Err(Error::ForeignPool);}
        if cr3()&ADDRESS_MASK==self.root()?.0{return Err(Error::Active);}
        let [root,pdpt,pd]=self.roots()?.each_ref().map(Allocation::frame);
        // Verify the live ownership path, not just individual leaf tokens.
        // Hardware may set accessed bits; compare only identity and policy.
        if !Self::table_link(unsafe{get(root,0)},pdpt)||
            !Self::table_link(unsafe{get(pdpt,2)},pd){return Err(Error::InvalidRoot);}
        Ok(())
    }
    fn table_link(entry:u64,frame:Frame)->bool{
        entry&ADDRESS_MASK==frame.0&&entry&(PRESENT|WRITE|USER|NX|(1<<7))==(PRESENT|WRITE|USER)
    }
    fn checked_table<const R:usize,const A:usize>(&self,pool:&FramePool<R,A>,slot:usize)->Result<(),Error>{
        let table=self.tables.get(slot).and_then(Option::as_ref).ok_or(Error::InvalidRoot)?;
        if !pool.owns(&table.allocation){return Err(Error::ForeignPool);}
        if table.index>=ENTRIES||table.live==0||
            table.live!=self.leaves.iter().flatten().filter(|l|l.index/ENTRIES==table.index).count()||
            !Self::table_link(unsafe{get(self.roots()?[2].frame(),table.index)},table.allocation.frame()){
            return Err(Error::InvalidRoot);
        }
        Ok(())
    }
    // The caller has validated the root and index. Check hardware entries
    // as well as software ownership before acquiring any physical frame.
    fn vacant_table<const R:usize,const A:usize>(&self,pool:&FramePool<R,A>,index:usize)->Result<Option<usize>,Error>{
        if self.leaf_slot(index).is_some(){return Err(Error::Occupied);}
        let table_index=index/ENTRIES;
        let existing=self.table_slot(table_index);
        if let Some(slot)=existing{
            self.checked_table(pool,slot)?;
            let table=self.tables[slot].as_ref().ok_or(Error::InvalidRoot)?;
            if unsafe{get(table.allocation.frame(),index%ENTRIES)}&PRESENT!=0{return Err(Error::InvalidRoot);}
        }else if unsafe{get(self.roots()?[2].frame(),table_index)}&PRESENT!=0{
            return Err(Error::InvalidRoot);
        }
        Ok(existing)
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
    /// Validate the complete range against live ownership before copying.
    /// No user virtual address is directly dereferenced.
    pub(crate) fn validate_user_range<const R:usize,const A:usize>(&self,pool:&FramePool<R,A>,address:u64,len:usize,writable:bool)->Result<(),Error>{
        self.checked(pool)?;
        if len==0{return Ok(());}
        let end=address.checked_add(len as u64).ok_or(Error::UserRange)?;
        if address<BASE||end>BASE+PRIVATE_PAGES as u64*PAGE_SIZE{return Err(Error::UserRange);}
        let mut current=address;
        while current<end{
            let index=((current-BASE)/PAGE_SIZE) as usize;
            let leaf=self.leaf_slot(index).and_then(|i|self.leaves[i].as_ref()).ok_or(Error::UserRange)?;
            if !pool.owns(&leaf.allocation){return Err(Error::ForeignPool);}
            let table=self.table_slot(index/ENTRIES).ok_or(Error::UserRange)?;
            self.checked_table(pool,table)?;
            let entry=self.pte(index)?;
            let required=PRESENT|USER|if writable{WRITE}else{0};
            if entry&required!=required||entry&ADDRESS_MASK!=leaf.allocation.frame().0{return Err(Error::UserRange);}
            current=(current&!(PAGE_SIZE-1))+PAGE_SIZE;
        }
        Ok(())
    }
    pub(crate) fn copy_from_user<const R:usize,const A:usize>(&self,pool:&FramePool<R,A>,address:u64,out:&mut[u8])->Result<(),Error>{
        self.validate_user_range(pool,address,out.len(),false)?;
        let mut done=0;
        while done<out.len(){
            let current=address+done as u64;
            let index=((current-BASE)/PAGE_SIZE) as usize;
            let offset=(current%PAGE_SIZE) as usize;
            let n=(out.len()-done).min(PAGE_SIZE as usize-offset);
            let frame=self.leaf_frame(index)?;
            // SAFETY: all mappings were validated, the space is inactive,
            // and the boot CPU exclusively owns the pool and address space.
            unsafe{core::ptr::copy_nonoverlapping((frame.0 as *const u8).add(offset),out.as_mut_ptr().add(done),n);}
            done+=n;
        }
        Ok(())
    }
    /// A failed preflight leaves every destination byte unchanged.
    pub(crate) fn copy_to_user<const R:usize,const A:usize>(&mut self,pool:&FramePool<R,A>,address:u64,input:&[u8])->Result<(),Error>{
        self.validate_user_range(pool,address,input.len(),true)?;
        let mut done=0;
        while done<input.len(){
            let current=address+done as u64;
            let index=((current-BASE)/PAGE_SIZE) as usize;
            let offset=(current%PAGE_SIZE) as usize;
            let n=(input.len()-done).min(PAGE_SIZE as usize-offset);
            let frame=self.leaf_frame(index)?;
            // SAFETY: inactive root, exclusive pool and checked writable pages.
            unsafe{core::ptr::copy_nonoverlapping(input.as_ptr().add(done),(frame.0 as *mut u8).add(offset),n);}
            done+=n;
        }
        Ok(())
    }
    fn anonymous_range(address:u64,pages:usize)->Result<core::ops::Range<usize>,Error>{
        if address<BASE||address%PAGE_SIZE!=0||!(1..=heimdall_executable::abi::MAX_MAP_PAGES).contains(&pages){return Err(Error::UserRange);}
        let start=usize::try_from((address-BASE)/PAGE_SIZE).map_err(|_|Error::UserRange)?;
        let end=start.checked_add(pages).filter(|n|*n<=STACK_GUARD).ok_or(Error::UserRange)?;
        Ok(start..end)
    }
    /// Map only previously empty, non-stack pages. Publish all or none.
    /// No executable mappings, arbitrary physical addresses or aliases.
    pub(crate) fn map_anonymous<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>,address:u64,pages:usize)->Result<(),Error>{
        self.checked(pool)?;
        let range=Self::anonymous_range(address,pages)?;
        for i in range.clone(){self.vacant_table(pool,i)?;}
        if self.leaves.iter().filter(|l|l.is_none()).count()<pages{return Err(Error::Capacity);}
        // Count distinct missing leaf tables as well as requested data
        // frames, before acquiring any physical allocation.
        let missing=(range.start/ENTRIES..=(range.end-1)/ENTRIES)
            .filter(|&table|self.table_slot(table).is_none()).count();
        if self.tables.iter().filter(|t|t.is_none()).count()<missing{return Err(Error::Capacity);}
        let required=pages+missing;
        if self.frames.checked_add(required).is_none_or(|n|n>self.frame_limit){return Err(Error::Capacity);}
        pool.check_capacity(required).map_err(|_|Error::Memory)?;
        let start=range.start;
        for i in range{
            if let Err(e)=self.map_flags(pool,i,USER|WRITE|NX){
                for done in start..i{self.unmap(pool,done)?;}
                return Err(e);
            }
            let slot=self.leaf_slot(i).ok_or(Error::InvalidRoot)?;
            self.leaves[slot].as_mut().ok_or(Error::InvalidRoot)?.anonymous=true;
        }
        Ok(())
    }
    /// Validate ownership and PTE identity for the entire anonymous interval.
    fn checked_anonymous<const R:usize,const A:usize>(&self,pool:&FramePool<R,A>,address:u64,pages:usize)->Result<core::ops::Range<usize>,Error>{
        self.checked(pool)?;
        let range=Self::anonymous_range(address,pages)?;
        for i in range.clone(){
            let leaf=self.leaf_slot(i).and_then(|s|self.leaves[s].as_ref()).filter(|l|l.anonymous).ok_or(Error::UserRange)?;
            let table=self.table_slot(i/ENTRIES).ok_or(Error::InvalidRoot)?;
            if !pool.owns(&leaf.allocation){return Err(Error::ForeignPool);}
            self.checked_table(pool,table)?;
            let entry=self.pte(i)?;
            if entry&(PRESENT|USER|NX)!=(PRESENT|USER|NX)||entry&ADDRESS_MASK!=leaf.allocation.frame().0{return Err(Error::InvalidRoot);}
        }
        Ok(range)
    }
    /// Only anonymous pages may be changed. Preserve NX, physical identity
    /// and hardware accessed/dirty bits. Inactive roots require no shootdown
    /// on the single CPU with PCID disabled.
    pub(crate) fn protect_anonymous<const R:usize,const A:usize>(&mut self,pool:&FramePool<R,A>,address:u64,pages:usize,writable:bool)->Result<(),Error>{
        for i in self.checked_anonymous(pool,address,pages)?{
            let table=self.table_slot(i/ENTRIES).and_then(|s|self.tables[s].as_ref()).ok_or(Error::InvalidRoot)?;
            let frame=table.allocation.frame();
            let entry=unsafe{get(frame,i%ENTRIES)};
            unsafe{put(frame,i%ENTRIES,(entry&!WRITE)|if writable{WRITE}else{0});}
        }
        Ok(())
    }
    /// Unmapping also accepts read-only anonymous pages.
    pub(crate) fn unmap_anonymous<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>,address:u64,pages:usize)->Result<(),Error>{
        for i in self.checked_anonymous(pool,address,pages)?{self.unmap(pool,i)?;}
        Ok(())
    }
    fn map<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>,index:usize,writable:bool)->Result<u64,Error>{
        self.map_flags(pool,index,NX|if writable{WRITE}else{0})
    }
    fn map_flags<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>,index:usize,flags:u64)->Result<u64,Error>{
        self.checked(pool)?;
        if index>=PRIVATE_PAGES{return Err(Error::InvalidIndex);}
        if flags&!(WRITE|USER|NX)!=0||flags&WRITE!=0&&flags&NX==0{return Err(Error::InvalidRoot);}
        let existing=self.vacant_table(pool,index)?;
        let leaf_slot=self.leaves.iter().position(Option::is_none).ok_or(Error::Capacity)?;
        let directory=self.roots()?[2].frame();
        let table_index=index/ENTRIES;
        let offset=index%ENTRIES;
        let required=if existing.is_some(){1}else{2};
        let next=self.frames.checked_add(required).filter(|n|*n<=self.frame_limit).ok_or(Error::Capacity)?;
        if let Some(slot)=existing{
            let table=self.tables[slot].as_mut().ok_or(Error::InvalidRoot)?;
            let pt=table.allocation.frame();
            let allocation=page(pool)?;
            unsafe{zero(allocation.frame());put(pt,offset,allocation.frame().0|PRESENT|flags);}
            table.live+=1;
            self.leaves[leaf_slot]=Some(Leaf{index,allocation,anonymous:false});
        }else{
            let slot=self.tables.iter().position(Option::is_none).ok_or(Error::Capacity)?;
            let [table,allocation]=pages::<2,R,A>(pool)?;
            let pt=table.frame();
            unsafe{
                zero(pt);zero(allocation.frame());
                put(pt,offset,allocation.frame().0|PRESENT|flags);
                // Publish the directory entry only after both allocations succeed.
                put(directory,table_index,pt.0|PRESENT|WRITE|USER);
            }
            self.tables[slot]=Some(Table{index:table_index,allocation:table,live:1});
            self.leaves[leaf_slot]=Some(Leaf{index,allocation,anonymous:false});
        }
        self.frames=next;
        Ok(BASE+index as u64*PAGE_SIZE)
    }
    fn unmap<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>,index:usize)->Result<(),Error>{
        self.checked(pool)?;
        if index>=PRIVATE_PAGES{return Err(Error::InvalidIndex);}
        let leaf_slot=self.leaf_slot(index).ok_or(Error::Missing)?;
        let slot=self.table_slot(index/ENTRIES).ok_or(Error::InvalidRoot)?;
        let directory=self.roots()?[2].frame();
        self.checked_table(pool,slot)?;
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
        self.frames-=1;
        table.live-=1;
        if table.live==0{
            unsafe{put(directory,index/ENTRIES,0);}
            pool.release(&table.allocation).map_err(|_|Error::Memory)?;
            self.tables[slot]=None;
            self.frames-=1;
        }
        Ok(())
    }
    /// SAFETY: callback must not switch CPUs/roots or let pointers into the
    /// private window escape. Interrupts may run only through the controlled
    /// user-entry boundary that returns with interrupts disabled.
    pub(crate) unsafe fn with_active<V,const R:usize,const A:usize>(&self,pool:&FramePool<R,A>,f:impl FnOnce()->V)->Result<V,Error>{
        // Never load CR3 before validating ownership and the live private
        // root links. Also check the shared supervisor mappings needed
        // by the executing kernel, ignoring hardware accessed bits.
        self.checked(pool)?;
        let shared=addr_of_mut!(heimdall_pdpt).cast::<u64>();
        let pdpt=self.roots()?[1].frame();
        for index in 0..2{
            let expected=unsafe{read_volatile(shared.add(index))};
            let actual=unsafe{get(pdpt,index)};
            if expected&PRESENT==0||expected&USER!=0||
                actual&!(1<<5)!=expected&!(1<<5){return Err(Error::InvalidRoot);}
        }
        let root=self.root()?;let previous=cr3();
        unsafe{set_cr3(root.0);}
        let _restore=Restore(previous);Ok(f())
    }
    fn destroy<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>)->Result<(),Error>{
        self.checked(pool)?;
        if self.leaves.iter().any(Option::is_some)||self.tables.iter().any(Option::is_some){return Err(Error::Busy);}
        if self.frames!=3{return Err(Error::InvalidRoot);}
        let roots=self.roots()?;
        pool.release_batch(&roots.each_ref()).map_err(|_|Error::Memory)?;
        self.roots=None;
        self.frames=0;Ok(())
    }
    pub(crate) fn clear<const R:usize,const A:usize>(&mut self,pool:&mut FramePool<R,A>)->Result<(),Error>{
        self.checked(pool)?;
        // Validate every token before the first release, so a foreign pool
        // or stale capability cannot cause a partially released space.
        if self.leaves.iter().flatten().any(|l|!pool.owns(&l.allocation))||
            self.tables.iter().flatten().any(|t|!pool.owns(&t.allocation)){return Err(Error::ForeignPool);}
        // Preflight every owned mapping and table count before releasing
        // even one frame. A later corrupt PTE must not partially tear down
        // a space that the caller may need to inspect or repair.
        for (slot,table) in self.tables.iter().enumerate(){
            if table.is_some(){self.checked_table(pool,slot)?;}
        }
        if self.frames!=3+self.tables.iter().flatten().count()+self.leaves.iter().flatten().count(){return Err(Error::InvalidRoot);}
        for leaf in self.leaves.iter().flatten(){
            let entry=self.pte(leaf.index)?;
            if entry&PRESENT==0||entry&ADDRESS_MASK!=leaf.allocation.frame().0{return Err(Error::InvalidRoot);}
        }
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
    // Activation must not enter the callback or load an invalid CR3
    // when the private or shared root path has been corrupted.
    let [root,pdpt,_]=b.roots()?.each_ref().map(Allocation::frame);
    for (table,index) in [(root,0),(pdpt,2),(pdpt,0),(pdpt,1)]{
        let entry=unsafe{get(table,index)};
        unsafe{put(table,index,entry&!PRESENT);}
        let rejected=unsafe{b.with_active(pool,||panic!("invalid root activated"))}==Err::<(),_>(Error::InvalidRoot);
        unsafe{put(table,index,entry);}
        if !rejected||cr3()!=boot{return Err(Error::Probe);}
    }
    let a_frame=a.leaf_frame(0)?;
    let b_frame=b.leaf_frame(0)?;
    if a_frame==b_frame||a.root()?==b.root()?{return Err(Error::Probe);}
    let readonly_pte=b.pte(1)?;
    if readonly_pte&(PRESENT|WRITE|NX)!=(PRESENT|NX){return Err(Error::Probe);}
    let av=av as *mut u64;let bv=bv as *mut u64;
    let initial_a=unsafe{a.with_active(pool,||{let old=read_volatile(av);write_volatile(av,0x11223344);old})?};
    let initial_b=unsafe{b.with_active(pool,||{let old=read_volatile(bv);write_volatile(bv,0x55667788);old})?};
    let again_a=unsafe{a.with_active(pool,||read_volatile(av))?};
    let again_b=unsafe{b.with_active(pool,||read_volatile(bv))?};
    if cr3()!=boot||initial_a!=0||initial_b!=0||again_a!=0x11223344||again_b!=0x55667788{return Err(Error::Probe);}
    // Corrupt the second leaf, then ensure teardown cannot release the
    // earlier valid leaf. Restore it before normal cleanup.
    let slot=b.table_slot(0).ok_or(Error::Probe)?;
    let table=b.tables[slot].as_ref().ok_or(Error::Probe)?.allocation.frame();
    let before_fault=pool.outstanding();
    unsafe{put(table,1,0);}
    let rejected=b.clear(pool)==Err(Error::InvalidRoot)&&pool.outstanding()==before_fault&&b.leaf_frame(0)==Ok(b_frame);
    unsafe{put(table,1,readonly_pte);}
    if !rejected{return Err(Error::Probe);}
    let directory=b.roots()?[2].frame();
    let link=unsafe{get(directory,0)};
    unsafe{put(directory,0,link&!USER);}
    let rejected=b.unmap(pool,0)==Err(Error::InvalidRoot)&&pool.outstanding()==before_fault;
    unsafe{put(directory,0,link);}
    if !rejected{return Err(Error::Probe);}
    // A corrupted live-count must not release a still-referenced table.
    b.tables[slot].as_mut().ok_or(Error::Probe)?.live=1;
    let rejected=b.unmap(pool,0)==Err(Error::InvalidRoot)&&pool.outstanding()==before_fault;
    b.tables[slot].as_mut().ok_or(Error::Probe)?.live=2;
    if !rejected{return Err(Error::Probe);}
    // The second target has an untracked present PTE. A full-range
    // preflight must reject before allocating/zeroing even the first page.
    let sentinel=page(pool)?;
    let sentinel_frame=sentinel.frame();
    unsafe{write_volatile(sentinel_frame.0 as *mut u64,0x1122334455667788);}
    pool.release(&sentinel).map_err(|_|Error::Memory)?;
    unsafe{put(table,3,readonly_pte);}
    let rejected=b.map_anonymous(pool,BASE+2*PAGE_SIZE,2)==Err(Error::InvalidRoot)&&
        pool.outstanding()==before_fault&&b.leaf_slot(2).is_none();
    unsafe{put(table,3,0);}
    let recovered=page(pool)?;
    let untouched=recovered.frame()==sentinel_frame&&
        unsafe{read_volatile(recovered.frame().0 as *const u64)}==0x1122334455667788;
    pool.release(&recovered).map_err(|_|Error::Memory)?;
    if !rejected||!untouched{return Err(Error::Probe);}
    a.unmap(pool,0)?;b.unmap(pool,0)?;b.unmap(pool,1)?;
    a.destroy(pool)?;b.destroy(pool)?;
    if cr3()!=boot||pool.available()!=before||pool.outstanding()!=outstanding{return Err(Error::Probe);}
    Ok(())
}

/// SAFETY: initialized user gates/TSS; bootstrap CPU; writable identity pool;
/// interrupts disabled. Executes only fixed test programs, not arbitrary binaries.
pub unsafe fn user_probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>,serial:&mut impl heimdall_hal::Console)->Result<(),Error>{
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
                space.with_active(pool,||crate::user::run(code,top,timer))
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
        // Capture the exact stage and returned hardware vector in the serial
        // log, even if a subsequent probe fails or never returns.
        fn report(serial:&mut impl heimdall_hal::Console,e:Exit){
            let _=serial.write(b"USER_EXIT ");
            for value in [e.kind,e.value,e.error]{
                let mut hex=[b'0';16];
                for (i,c) in hex.iter_mut().enumerate(){*c=b"0123456789abcdef"[((value>>(60-4*i))&15) as usize];}
                let _=serial.write(&hex);let _=serial.write(b" ");
            }
            let _=serial.write(b"\r\n");
        }
        let mut test=|name:&[u8],bytes:&[u8],expected:Exit|->Result<(),Error>{
            let _=serial.write(name);let e=run(bytes,false)?;report(serial,e);
            if e!=expected{return Err(Error::Probe);}Ok(())
        };
        test(b"USER_BREAKPOINT\r\n",&[0xcc],Exit{kind:4,value:3,error:0})?;
        test(b"USER_SINGLESTEP\r\n",&[0x9c,0x48,0x81,0x0c,0x24,0,1,0,0,0x9d,0x90,0xcd,0x80],Exit{kind:4,value:1,error:0})?;
        // movabs rsp,0x0000800000001000; push rax. The decremented
        // effective address must remain noncanonical, not cross the boundary.
        test(b"USER_SYSCALL_DISABLED\r\n",&[0x0f,0x05],Exit{kind:4,value:6,error:0})?;
        let _=serial.write(b"USER_STACK_FAULT\r\n");
        let e=run(&[0x48,0xbc,0,0x10,0,0,0,0x80,0,0,0x50],false)?;report(serial,e);
        // Hardware reports #SS and newer QEMU TCG reports #GP for this
        // noncanonical stack access. Older QEMU TCG (8.2) skips the canonical
        // check and walks PML4[256], which no user root maps, so it reports a
        // not-present user write at exactly the noncanonical address. Each
        // outcome must terminate only the user task; any other exit fails.
        let unchecked_canonical=Exit{kind:1,value:0x0000_8000_0000_0ff8,error:6};
        if e!=(Exit{kind:4,value:12,error:0})&&e!=(Exit{kind:2,value:0,error:0})&&e!=unchecked_canonical{return Err(Error::Probe);}
        let _=serial.write(b"USER_RETURN_FRAME\r\n");
        let mut bad=crate::user::Context::new(code,0x0000_8000_0000_0000);
        let e=unsafe{space.with_active(pool,||bad.resume(false))?};report(serial,e);
        if e!=(Exit{kind:4,value:13,error:0}){return Err(Error::Probe);}
        let _=serial.write(b"USER_SYSENTER_DISABLED\r\n");
        let e=run(&[0x0f,0x34],false)?;report(serial,e);
        if e.kind!=2&&e!=(Exit{kind:4,value:6,error:0}){return Err(Error::Probe);}
        // Fresh invocations have zero XMM registers, including after a
        // previous user invocation wrote one. movq rax,xmm0; int 0x80
        let read_xmm=[0x66,0x48,0x0f,0x7e,0xc0,0xcd,0x80];
        if run(&read_xmm,false)?!=(Exit{kind:0,value:0,error:0}){return Err(Error::Probe);}
        // mov eax,42; movq xmm0,rax; int 0x80
        if run(&[0xb8,42,0,0,0,0x66,0x48,0x0f,0x6e,0xc0,0xcd,0x80],false)?.value!=42{return Err(Error::Probe);}
        if run(&read_xmm,false)?.value!=0{return Err(Error::Probe);}
        // fninit; fld1; fistp qword [rsp-8]; mov rax,[rsp-8]; int 0x80
        if run(&[0xdb,0xe3,0xd9,0xe8,0xdf,0x7c,0x24,0xf8,0x48,0x8b,0x44,0x24,0xf8,0xcd,0x80],false)?!=
            (Exit{kind:0,value:1,error:0}){return Err(Error::Probe);}
        // A real timer IRQ suspends a noncooperative ring-3 loop.
        if run(&[0xeb,0xfe],true)?.kind!=3{return Err(Error::Probe);}
        // Another invocation must succeed after every fault and interrupt.
        if run(&[0xb8,42,0,0,0,0xcd,0x80],false)?.value!=42{return Err(Error::Probe);}
        // Exercise the new copy-out and permission transitions with pages
        // spanning a directory boundary, including actual user write faults.
        let address=BASE+511*PAGE_SIZE;
        space.map_anonymous(pool,address,2)?;
        let cross=address+PAGE_SIZE-2;
        space.copy_to_user(pool,cross,b"ABCD")?;
        space.protect_anonymous(pool,address+PAGE_SIZE,1,false)?;
        if space.copy_to_user(pool,cross,b"WXYZ")!=Err(Error::UserRange)||
            space.protect_anonymous(pool,address,3,false)!=Err(Error::UserRange){return Err(Error::Probe);}
        let mut bytes=[0;4];space.copy_from_user(pool,cross,&mut bytes)?;
        if &bytes!=b"ABCD"{return Err(Error::Probe);}
        space.copy_to_user(pool,address,b"ok")?;
        if space.copy_to_user(pool,code,b"x")!=Err(Error::UserRange){return Err(Error::Probe);}
        let mut write=[0x48,0xb8,0,0,0,0,0,0,0,0,0xc6,0,0x90,0xcd,0x80];
        write[2..10].copy_from_slice(&(address+PAGE_SIZE).to_le_bytes());
        unsafe{zero(frame);core::ptr::copy_nonoverlapping(write.as_ptr(),frame.0 as *mut u8,write.len());}
        let exit=unsafe{space.with_active(pool,||crate::user::run(code,top,false))?};
        if exit.kind!=1||exit.value!=address+PAGE_SIZE||exit.error&7!=7{return Err(Error::Probe);}
        space.protect_anonymous(pool,address+PAGE_SIZE,1,true)?;
        let exit=unsafe{space.with_active(pool,||crate::user::run(code,top,false))?};
        if exit.kind!=0{return Err(Error::Probe);}
        space.copy_from_user(pool,address+PAGE_SIZE,&mut bytes[..1])?;
        if bytes[0]!=0x90{return Err(Error::Probe);}
        space.protect_anonymous(pool,address,2,false)?;
        space.unmap_anonymous(pool,address,2)?;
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
            contexts[i].seed_xmm15(0xface_0000_0000_0000+i as u64);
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
            let exit=unsafe{space.with_active(pool,||contexts[i].resume(true))?};
            if exit.kind!=3||contexts[i].regs[..14]!=expected[i][..14]||
                contexts[i].regs[14]<previous||contexts[i].xmm15()!=0xface_0000_0000_0000+i as u64{return Err(Error::Probe);}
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
            // movq rax,xmm15; int 0x80. Verify the resumed hardware state,
            // not merely the memory image of the saved vector register.
            let finish=[0x66u8,0x4c,0x0f,0x7e,0xf8,0xcd,0x80];
            unsafe{core::ptr::copy_nonoverlapping(finish.as_ptr(),code.0 as *mut u8,finish.len());}
            contexts[i].rip=BASE;
            let exit=unsafe{space.with_active(pool,||contexts[i].resume(false))?};
            if exit.kind!=0||exit.value!=0xface_0000_0000_0000+i as u64||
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
            unsafe{space.with_active(pool,||write_volatile(address as *mut u64,0x1234+i as u64))?;}
        }
        let mapped=pool.outstanding();
        if mapped!=live+3+3+4||space.map(pool,1024,true)!=Err(Error::Capacity)||
            space.map(pool,PRIVATE_PAGES,true)!=Err(Error::InvalidIndex)||pool.outstanding()!=mapped{return Err(Error::Probe);}
        for (i,index) in indices.into_iter().enumerate(){
            let value=unsafe{space.with_active(pool,||read_volatile((BASE+index as u64*PAGE_SIZE) as *const u64))?};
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
            // Leave exactly one tracking slot: the table/leaf group must
            // fail before either frame is acquired or published.
            let count=A.checked_sub(pool.outstanding()+1).ok_or(Error::Memory)?;
            for item in &mut held[..count]{*item=Some(page(pool)?);}
            let before=pool.available();let live=pool.outstanding();
            if space.map(pool,1024,true)!=Err(Error::Memory)||pool.available()!=before||
                pool.outstanding()!=live||space.pte(1024)!=Err(Error::Missing){return Err(Error::Probe);}
            Ok(())
        })();
        for token in held.iter_mut(){if let Some(token)=token.take(){pool.release(&token).map_err(|_|Error::Memory)?;}}
        attempt?;
        // Verify multi-page preflight on table-capacity and tracking
        // exhaustion; neither request may publish a partial mapping.
        space.unmap(pool,1)?;
        let before=pool.available();let live=pool.outstanding();
        let boundary=BASE+1023*PAGE_SIZE;
        if space.map_anonymous(pool,boundary,2)!=Err(Error::Capacity)||
            space.pte(1023)!=Err(Error::Missing)||space.pte(1024)!=Err(Error::Missing)||
            pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
        let attempt=(||->Result<(),Error>{
            let count=A.checked_sub(pool.outstanding()+2).ok_or(Error::Memory)?;
            for item in &mut held[..count]{*item=Some(page(pool)?);}
            let before=pool.available();let live=pool.outstanding();
            if space.map_anonymous(pool,BASE+1022*PAGE_SIZE,2)!=Err(Error::Memory)||
                space.pte(1022)!=Err(Error::Missing)||space.pte(1023)!=Err(Error::Missing)||
                pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
            Ok(())
        })();
        for token in held.iter_mut(){if let Some(token)=token.take(){pool.release(&token).map_err(|_|Error::Memory)?;}}
        attempt?;
        let address=space.map(pool,1024,true)?;
        if unsafe{space.with_active(pool,||read_volatile(address as *const u64))?}!=0{return Err(Error::Probe);}
        Ok(())
    })();
    space.clear(pool)?;
    if cr3()!=boot||pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    checked
}

/// The validated image occupies the private window except its reserved
/// stack/guard range. All pages remain owned by the returned address space.
pub(crate) unsafe fn load_elf<const R:usize,const A:usize>(pool:&mut FramePool<R,A>,bytes:&[u8])->Result<(Space,crate::user::Context),Error>{
    unsafe{load_elf_limited(pool,bytes,usize::MAX)}
}
pub(crate) unsafe fn load_elf_limited<const R:usize,const A:usize>(pool:&mut FramePool<R,A>,bytes:&[u8],frame_limit:usize)->Result<(Space,crate::user::Context),Error>{
    let guard=STACK_GUARD;
    let image=heimdall_executable::Image::<16>::parse(bytes,BASE,BASE+guard as u64*PAGE_SIZE)
        .map_err(|_|Error::Executable)?;
    // All load pages are disjoint by ELF validation. Count unique directory
    // indices with a fixed bitmap, including the reserved user stack table.
    // Reject oversized images before allocating even the first root.
    let mut leaves=STACK_PAGES;
    let mut tables=[0u64;ENTRIES/64];
    for table in (guard+1)/ENTRIES..ENTRIES{tables[table/64]|=1u64<<(table%64);}
    for segment in image.segments(){
        let start=((segment.page_start()-BASE)/PAGE_SIZE) as usize;
        let end=((segment.checked_page_end().map_err(|_|Error::Executable)?-BASE)/PAGE_SIZE) as usize;
        leaves=leaves.checked_add(end-start).filter(|n|*n<=SPACE_LEAVES).ok_or(Error::Capacity)?;
        for table in start/ENTRIES..=(end-1)/ENTRIES{tables[table/64]|=1u64<<(table%64);}
    }
    let table_count=tables.iter().map(|n|n.count_ones() as usize).sum::<usize>();
    let required=3+table_count+leaves;
    if table_count>SPACE_TABLES||required>frame_limit{return Err(Error::Capacity);}
    pool.check_capacity(required).map_err(|_|Error::Memory)?;
    let mut space=unsafe{Space::new_limited(pool,frame_limit)?};
    let result=(||->Result<(),Error>{
        for segment in image.segments(){
            let flags=USER|if segment.writable{WRITE}else{0}|if segment.executable{0}else{NX};
            let mut address=segment.page_start();
            let end=segment.checked_page_end().map_err(|_|Error::Executable)?;
            while address<end{
                let index=((address-BASE)/PAGE_SIZE) as usize;
                space.map_flags(pool,index,flags)?;
                let frame=space.leaf_frame(index)?;
                let copy_start=address.max(segment.address);
                let copy_end=(address+PAGE_SIZE).min(segment.address+segment.data.len() as u64);
                if copy_start<copy_end{
                    let source=(copy_start-segment.address) as usize;
                    let dest=(copy_start-address) as usize;
                    let n=(copy_end-copy_start) as usize;
                    unsafe{core::ptr::copy_nonoverlapping(segment.data.as_ptr().add(source),(frame.0 as *mut u8).add(dest),n);}
                }
                address+=PAGE_SIZE;
            }
        }
        for index in guard+1..PRIVATE_PAGES{space.map_flags(pool,index,USER|WRITE|NX)?;}
        Ok(())
    })();
    if let Err(e)=result{space.clear(pool)?;return Err(e);}
    Ok((space,crate::user::Context::new(image.entry(),BASE+PRIVATE_PAGES as u64*PAGE_SIZE)))
}
/// SAFETY: bootstrap CPU, user gates/TSS initialized, exclusive frame pool.
pub unsafe fn elf_probe<const R:usize,const A:usize>(pool:&mut FramePool<R,A>)->Result<(),Error>{
    fn put(b:&mut[u8],offset:usize,value:u64,len:usize){b[offset..offset+len].copy_from_slice(&value.to_le_bytes()[..len]);}
    let mut elf=[0u8;8192+8];
    elf[..7].copy_from_slice(&[0x7f,b'E',b'L',b'F',2,1,1]);
    let data=BASE+0x200000;
    // Two PT_LOAD records: RX code, and separate RW data/BSS.
    for (o,v,n) in [(16,2,2),(18,62,2),(20,1,4),(24,BASE,8),(32,64,8),(52,64,2),(54,56,2),(56,2,2),
        (64,1,4),(68,5,4),(72,4096,8),(80,BASE,8),(96,22,8),(104,22,8),(112,4096,8),
        (120,1,4),(124,6,4),(128,8192,8),(136,data,8),(152,8,8),(160,4096+8,8),(168,4096,8)]{put(&mut elf,o,v,n);}
    // movabs rbx,data; mov rax,[rbx]; add rax,[rbx+4096]; int 0x80
    let mut code=[0x48,0xbb,0,0,0,0,0,0,0,0,0x48,0x8b,0x03,0x48,0x03,0x83,0x00,0x10,0x00,0x00,0xcd,0x80];
    code[2..10].copy_from_slice(&data.to_le_bytes());elf[4096..4096+code.len()].copy_from_slice(&code);
    put(&mut elf,8192,42,8);
    let before=pool.available();let live=pool.outstanding();let boot=cr3();
    let (mut space,mut context)=unsafe{load_elf(pool,&elf)?};
    let exit=unsafe{space.with_active(pool,||context.resume(false))?};
    let valid=exit.kind==0&&exit.value==42&&space.pte(0)?&(PRESENT|USER|WRITE|NX)==PRESENT|USER&&
        space.pte(512)?&(PRESENT|USER|WRITE|NX)==PRESENT|USER|WRITE|NX;
    space.clear(pool)?;
    if !valid||cr3()!=boot||pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    // Over-capacity image validates structurally but cannot be loaded.
    put(&mut elf,160,40*PAGE_SIZE,8);
    if !matches!(unsafe{load_elf(pool,&elf)},Err(Error::Capacity))||
        pool.available()!=before||pool.outstanding()!=live{return Err(Error::Probe);}
    Ok(())
}
