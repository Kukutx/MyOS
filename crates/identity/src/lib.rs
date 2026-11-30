#![no_std]
#![forbid(unsafe_code)]
//! Process/boot-local non-reusable identities for capability domains.
//! The counter is touched once per issuer, not once per operation.
use core::{num::NonZeroUsize,sync::atomic::{AtomicUsize,Ordering}};
static NEXT:AtomicUsize=AtomicUsize::new(1);
#[derive(Debug,Clone,Copy,PartialEq,Eq,Hash)]
pub struct Domain(NonZeroUsize);
impl Domain{
    /// Numeric equality token for adapters using a shared identity namespace.
    /// Local to this boot/process; not a persistent ID or authentication.
    pub fn token(self)->u128{self.0.get() as u128}
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Exhausted;
#[derive(Debug,Default)]
pub struct Issuer{domain:Option<Domain>}
impl Issuer{
    pub const fn new()->Self{Self{domain:None}}
    pub fn current(&self)->Option<Domain>{self.domain}
    pub fn issue(&mut self)->Result<Domain,Exhausted>{
        if let Some(domain)=self.domain{return Ok(domain);}
        let mut candidate=NEXT.load(Ordering::Relaxed);
        let id=loop{
            let next=candidate.checked_add(1).ok_or(Exhausted)?;
            match NEXT.compare_exchange_weak(candidate,next,Ordering::Relaxed,Ordering::Relaxed){
                Ok(id)=>break id,
                Err(observed)=>candidate=observed,
            }
        };
        let domain=Domain(NonZeroUsize::new(id).ok_or(Exhausted)?);
        self.domain=Some(domain);Ok(domain)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn stable_and_distinct(){
        let mut a=Issuer::new();let mut b=Issuer::new();
        assert_eq!(a.current(),None);let x=a.issue().unwrap();let y=b.issue().unwrap();
        assert_ne!(x,y);assert_eq!(a.issue(),Ok(x));assert_eq!(b.current(),Some(y));
        let mut c=Issuer::new();assert_ne!(c.issue().unwrap(),x);
    }
}
