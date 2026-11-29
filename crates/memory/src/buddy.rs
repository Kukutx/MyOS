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
        let owner=self.owner();
        self.nodes[index]=Node{largest:None,generation,allocated:true};
        self.generation=generation;self.free_pages-=1u64<<order;
        self.refresh(index,order);
        Ok(Allocation{node:index,owner,generation,frame:Frame(address),order,_brand:PhantomData})
    }
    pub fn release(&mut self,allocation:&Allocation<'a>)->Result<(),Error>{
        if allocation.owner!=self.owner(){return Err(Error::InvalidAllocation);}
        let node=self.nodes.get_mut(allocation.node).ok_or(Error::InvalidAllocation)?;
        if !node.allocated||node.generation!=allocation.generation{return Err(Error::InvalidAllocation);}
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
