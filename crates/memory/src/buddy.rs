//! Caller-backed binary buddy allocator. Allocation and release visit at most
//! one root-to-leaf path. No heap, platform dependency or unsafe code.
use core::marker::PhantomData;
use crate::{Frame,PAGE_SIZE};
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{Geometry,Metadata,Exhausted,GenerationExhausted,InvalidAllocation}
#[derive(Debug,Clone,Copy)]
pub struct Node{largest:Option<u8>,generation:u64,allocated:bool}
impl Node{pub const EMPTY:Self=Self{largest:None,generation:0,allocated:false};}
#[derive(Debug)]
pub struct Allocation<'a>{
    node:usize,owner:usize,generation:u64,frame:Frame,order:u8,
    // Keep the backing metadata borrowed for the lifetime of a live token.
    _brand:PhantomData<fn(&'a mut [Node])->&'a mut [Node]>,
}
impl Allocation<'_>{
    pub fn frame(&self)->Frame{self.frame}
    pub fn order(&self)->u8{self.order}
    pub fn pages(&self)->u64{1u64<<self.order}
}
pub struct Buddy<'a>{nodes:&'a mut [Node],base:u64,order:u8,generation:u64,free_pages:u64}
impl<'a> Buddy<'a>{
    pub fn metadata_len(order:u8)->Option<usize>{1usize.checked_shl(u32::from(order)+1)?.checked_sub(1)}
    pub fn new(base:Frame,order:u8,metadata:&'a mut[Node])->Result<Self,Error>{
        let pages=1u64.checked_shl(order.into()).ok_or(Error::Geometry)?;
        let bytes=pages.checked_mul(PAGE_SIZE).ok_or(Error::Geometry)?;
        if base.0%bytes!=0||base.0.checked_add(bytes).is_none(){return Err(Error::Geometry);}
        let len=Self::metadata_len(order).ok_or(Error::Geometry)?;
        let nodes=metadata.get_mut(..len).ok_or(Error::Metadata)?;
        for (i,node) in nodes.iter_mut().enumerate(){
            let depth=(usize::BITS-1-(i+1).leading_zeros()) as u8;
            *node=Node{largest:Some(order-depth),..Node::EMPTY};
        }
        Ok(Self{nodes,base:base.0,order,generation:0,free_pages:pages})
    }
    pub fn available(&self)->u64{self.free_pages}
    pub fn largest_order(&self)->Option<u8>{self.nodes[0].largest}
    fn owner(&self)->usize{self.nodes.as_ptr() as usize}
    fn refresh(&mut self,mut index:usize,mut order:u8){
        while index!=0{
            index=(index-1)/2;
            let left=self.nodes[index*2+1].largest;
            let right=self.nodes[index*2+2].largest;
            let largest=if left==Some(order)&&right==Some(order){Some(order+1)}else{left.max(right)};
            self.nodes[index].largest=largest;order+=1;
        }
    }
    pub fn allocate(&mut self,order:u8)->Result<Allocation<'a>,Error>{
        if self.largest_order().is_none_or(|o|o<order){return Err(Error::Exhausted);}
        let generation=self.generation.checked_add(1).ok_or(Error::GenerationExhausted)?;
        let mut index=0usize;let mut level=self.order;let mut address=self.base;
        while level>order{
            level-=1;let left=index*2+1;
            if self.nodes[left].largest.is_some_and(|o|o>=order){index=left;}
            else{index=left+1;address+=(1u64<<level)*PAGE_SIZE;}
        }
        Ok(self.publish(index,Frame(address),order,generation))
    }
    fn publish(&mut self,index:usize,frame:Frame,order:u8,generation:u64)->Allocation<'a>{
        let owner=self.owner();
        self.nodes[index]=Node{largest:None,generation,allocated:true};
        self.generation=generation;self.free_pages-=1u64<<order;
        self.refresh(index,order);
        Allocation{node:index,owner,generation,frame,order,_brand:PhantomData}
    }
    /// Reserve an exact aligned extent without relocating existing owners.
    /// Ancestors must also be checked: a fully allocated large block has
    /// free-looking descendant metadata until it is released.
    pub fn allocate_at(&mut self,frame:Frame,order:u8)->Result<Allocation<'a>,Error>{
        if order>self.order{return Err(Error::Geometry);}
        let bytes=(1u64<<order)*PAGE_SIZE;
        let offset=frame.0.checked_sub(self.base).ok_or(Error::Geometry)?;
        let arena=(1u64<<self.order)*PAGE_SIZE;
        if offset%bytes!=0||offset>=arena{return Err(Error::Geometry);}
        let depth=self.order-order;
        let index=((1usize<<depth)-1)+(offset/bytes) as usize;
        let mut ancestor=index;
        while ancestor!=0{
            ancestor=(ancestor-1)/2;
            if self.nodes[ancestor].allocated{return Err(Error::Exhausted);}
        }
        if self.nodes[index].largest!=Some(order){return Err(Error::Exhausted);}
        let generation=self.generation.checked_add(1).ok_or(Error::GenerationExhausted)?;
        Ok(self.publish(index,frame,order,generation))
    }
    pub fn owns(&self,allocation:&Allocation<'a>)->bool{
        allocation.owner==self.owner()&&self.nodes.get(allocation.node)
            .is_some_and(|node|node.allocated&&node.generation==allocation.generation)
    }
    /// Change the order without moving the base address. Shrinking returns
    /// the trailing buddies; growing requires every right buddy to be free.
    /// A failed resize changes neither the token nor allocator metadata.
    /// Newly acquired pages are not initialized by this metadata allocator.
    pub fn resize(&mut self,allocation:&mut Allocation<'a>,order:u8)->Result<(),Error>{
        if !self.owns(allocation){return Err(Error::InvalidAllocation);}
        if order>self.order{return Err(Error::Geometry);}
        let old=allocation.order;
        if order==old{return Ok(());}
        let generation=self.generation.checked_add(1).ok_or(Error::GenerationExhausted)?;
        let mut target=allocation.node;
        if order>old{
            for level in old..order{
                // Only a left child can keep its base when growing.
                if target==0||target%2==0||self.nodes[target+1].largest!=Some(level){
                    return Err(Error::Exhausted);
                }
                target=(target-1)/2;
            }
        }else{
            for _ in order..old{target=2*target+1;}
        }
        // Free the original node before publishing its replacement. All
        // intermediate states are private to the exclusive allocator borrow.
        self.nodes[allocation.node]=Node{largest:Some(old),..Node::EMPTY};
        self.free_pages+=1u64<<old;
        self.refresh(allocation.node,old);
        *allocation=self.publish(target,allocation.frame,order,generation);
        Ok(())
    }
    pub fn release(&mut self,allocation:&Allocation<'a>)->Result<(),Error>{
        if !self.owns(allocation){return Err(Error::InvalidAllocation);}
        let node=&mut self.nodes[allocation.node];
        *node=Node{largest:Some(allocation.order),..Node::EMPTY};
        self.free_pages+=allocation.pages();
        self.refresh(allocation.node,allocation.order);Ok(())
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn splits_merges_and_rejects_stale(){
        let mut nodes=[Node::EMPTY;31];let mut a=Buddy::new(Frame(0x10000),4,&mut nodes).unwrap();
        let x=a.allocate(2).unwrap();let y=a.allocate(2).unwrap();let z=a.allocate(3).unwrap();
        assert_eq!(x.frame(),Frame(0x10000));assert_eq!(y.frame(),Frame(0x14000));
        assert_eq!(a.available(),0);assert!(matches!(a.allocate(0),Err(Error::Exhausted)));
        a.release(&y).unwrap();a.release(&x).unwrap();assert_eq!(a.largest_order(),Some(3));
        let p=a.allocate(3).unwrap();assert_eq!(p.frame(),x.frame());
        assert_eq!(a.release(&x),Err(Error::InvalidAllocation));
        a.release(&p).unwrap();a.release(&z).unwrap();assert_eq!(a.largest_order(),Some(4));assert_eq!(a.available(),16);
    }
    #[test]fn cross_arena_and_geometry(){
        let mut x=[Node::EMPTY;7];let mut y=[Node::EMPTY;7];
        assert!(matches!(Buddy::new(Frame(0x1000),2,&mut x),Err(Error::Geometry)));
        let mut a=Buddy::new(Frame(0x4000),2,&mut x).unwrap();
        let mut b=Buddy::new(Frame(0x8000),2,&mut y).unwrap();
        let t=a.allocate(0).unwrap();let u=b.allocate(0).unwrap();
        assert_eq!(b.release(&t),Err(Error::InvalidAllocation));
        a.release(&t).unwrap();b.release(&u).unwrap();
    }
    #[test]fn exact_reservation_and_in_place_resize_preserve_ownership(){
        let mut nodes=[Node::EMPTY;31];let mut a=Buddy::new(Frame(0x10000),4,&mut nodes).unwrap();
        let mut x=a.allocate_at(Frame(0x10000),2).unwrap();
        assert!(matches!(a.allocate_at(Frame(0x11000),0),Err(Error::Exhausted)));
        assert!(matches!(a.allocate_at(Frame(0x10000),3),Err(Error::Exhausted)));
        assert!(matches!(a.allocate_at(Frame(0x11000),1),Err(Error::Geometry)));
        assert!(matches!(a.allocate_at(Frame(0x20000),0),Err(Error::Geometry)));
        let y=a.allocate_at(Frame(0x14000),2).unwrap();
        assert_eq!(a.resize(&mut x,3),Err(Error::Exhausted));
        assert_eq!((x.order(),a.available()),(2,8));assert!(a.owns(&x));
        a.release(&y).unwrap();a.resize(&mut x,3).unwrap();
        assert_eq!((x.frame(),x.order(),a.available()),(Frame(0x10000),3,8));
        assert!(matches!(a.allocate_at(Frame(0x16000),0),Err(Error::Exhausted)));
        a.resize(&mut x,0).unwrap();
        assert_eq!((x.frame(),x.order(),a.available()),(Frame(0x10000),0,15));
        let mut right=a.allocate_at(Frame(0x11000),0).unwrap();
        assert_eq!(a.resize(&mut right,1),Err(Error::Exhausted));
        assert!(a.owns(&right));a.release(&right).unwrap();
        a.resize(&mut x,4).unwrap();assert_eq!(a.available(),0);
        let before=x.generation;a.generation=u64::MAX;
        assert_eq!(a.resize(&mut x,0),Err(Error::GenerationExhausted));
        assert_eq!(x.generation,before);assert_eq!(a.available(),0);
        a.release(&x).unwrap();assert!(!a.owns(&x));
        assert_eq!(a.resize(&mut x,1),Err(Error::InvalidAllocation));
        assert_eq!(a.largest_order(),Some(4));assert_eq!(a.available(),16);
    }
    #[test]fn mixed_exact_allocation_resize_and_release_match_independent_bitmap(){
        fn mask(first:u64,order:u8)->u64{
            let pages=1u64<<order;
            if pages==64{u64::MAX}else{((1u64<<pages)-1)<<first}
        }
        fn first_fit(bits:u64,order:u8)->Option<u64>{
            let pages=1u64<<order;
            (0..64/pages).map(|i|i*pages).find(|&first|bits&mask(first,order)==0)
        }
        const BASE:u64=0x40000;
        let mut nodes=[Node::EMPTY;127];
        let mut arena=Buddy::new(Frame(BASE),6,&mut nodes).unwrap();
        let mut live:[Option<Allocation<'_>>;16]=[const{None};16];
        let mut bits=0u64;let mut rng=0x56de21c9u32;
        let mut counts=[0usize;4];
        for _ in 0..8192{
            rng=rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let slot=((rng>>8) as usize)%live.len();
            let order=((rng>>24)%7) as u8;
            let op=((rng>>20)&3) as usize;
            counts[op]+=1;
            if let Some(token)=live[slot].as_mut(){
                let first=(token.frame().0-BASE)/PAGE_SIZE;
                let old=token.order();
                let previous=(token.node,token.generation,arena.generation);
                if op==0{
                    arena.release(token).unwrap();
                    assert!(!arena.owns(token));
                    assert_eq!(arena.release(token),Err(Error::InvalidAllocation));
                    bits&=!mask(first,old);
                    live[slot]=None;
                }else{
                    let rest=bits&!mask(first,old);
                    let can_resize=first%(1u64<<order)==0&&rest&mask(first,order)==0;
                    let result=arena.resize(token,order);
                    if can_resize{
                        assert_eq!(result,Ok(()));
                        assert_eq!((token.frame(),token.order()),(Frame(BASE+first*PAGE_SIZE),order));
                        if order==old{assert_eq!((token.node,token.generation,arena.generation),previous);}
                        bits=rest|mask(first,order);
                    }else{
                        assert_eq!(result,Err(Error::Exhausted));
                        assert_eq!((token.node,token.generation,arena.generation),previous);
                        assert_eq!((token.frame(),token.order()),(Frame(BASE+first*PAGE_SIZE),old));
                    }
                }
            }else{
                let previous=arena.generation;
                let result=if op%2==0{
                    let first=first_fit(bits,order);
                    let result=arena.allocate(order);
                    match first{
                        Some(i)=>assert_eq!(result.as_ref().unwrap().frame(),Frame(BASE+i*PAGE_SIZE)),
                        None=>assert!(matches!(&result,Err(Error::Exhausted))),
                    }
                    result
                }else{
                    // Include misaligned exact requests and the exclusive
                    // end of the arena, not merely valid aligned positions.
                    let first=u64::from((rng>>2)%65);
                    let result=arena.allocate_at(Frame(BASE+first*PAGE_SIZE),order);
                    if first>=64||first%(1u64<<order)!=0{
                        assert!(matches!(&result,Err(Error::Geometry)));
                    }else if bits&mask(first,order)!=0{
                        assert!(matches!(&result,Err(Error::Exhausted)));
                    }else{
                        assert_eq!(result.as_ref().unwrap().frame(),Frame(BASE+first*PAGE_SIZE));
                    }
                    result
                };
                match result{
                    Ok(token)=>{
                        let first=(token.frame().0-BASE)/PAGE_SIZE;
                        let occupied=mask(first,token.order());
                        assert_eq!(bits&occupied,0);bits|=occupied;live[slot]=Some(token);
                    }
                    Err(_)=>assert_eq!(arena.generation,previous),
                }
            }
            assert_eq!(arena.available(),64-u64::from(bits.count_ones()));
            assert_eq!(arena.largest_order(),(0..=6).rev().find(|&order|first_fit(bits,order).is_some()));
            let mut observed=0;
            for token in live.iter().flatten(){
                assert!(arena.owns(token));
                let occupied=mask((token.frame().0-BASE)/PAGE_SIZE,token.order());
                assert_eq!(observed&occupied,0);observed|=occupied;
            }
            assert_eq!(observed,bits);
        }
        assert!(counts.iter().all(|&n|n>1000));
        for token in live.iter().flatten(){arena.release(token).unwrap();}
        assert_eq!((arena.available(),arena.largest_order()),(64,Some(6)));
    }
    #[test]fn deterministic_fragmentation_model(){
        let mut nodes=[Node::EMPTY;127];let mut a=Buddy::new(Frame(0x40000),6,&mut nodes).unwrap();
        let mut live:[Option<Allocation<'_>>;32]=[const{None};32];
        let mut bits=0u64;let mut seed=17u32;
        for _ in 0..4096{
            seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let slot=(seed as usize>>16)%live.len();
            if let Some(t)=live[slot].take(){
                let first=(t.frame().0-0x40000)/PAGE_SIZE;let mask=((1u64<<t.pages())-1)<<first;
                assert_eq!(bits&mask,mask);bits&=!mask;a.release(&t).unwrap();
            }else{
                let order=((seed>>24)%4) as u8;
                if let Ok(t)=a.allocate(order){
                    let first=(t.frame().0-0x40000)/PAGE_SIZE;let mask=((1u64<<t.pages())-1)<<first;
                    assert_eq!(first%t.pages(),0);assert_eq!(bits&mask,0);bits|=mask;live[slot]=Some(t);
                }
            }
            assert_eq!(a.available(),64-u64::from(bits.count_ones()));
        }
        for t in live.iter().flatten(){a.release(t).unwrap();}
        assert_eq!(a.largest_order(),Some(6));
    }
}
