//! Read-only resource and capability discovery. Never probe BAR sizes by writing.
use super::{ConfigAccess,Error,Function};
#[cfg(test)]
use super::Address;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Bar{Unused,Io{base:u32},Memory32{base:u32,prefetchable:bool},Memory64{base:u64,prefetchable:bool},Below1M{base:u32,prefetchable:bool},Continuation}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum DiscoverError{Config(Error),Header,Malformed,Capacity}
impl From<Error> for DiscoverError{fn from(e:Error)->Self{Self::Config(e)}}
/// Type 0 endpoints have six BAR slots; type 1 bridges have two. This
/// reports programmed addresses only, not whether decode is enabled or sizes.
pub fn bars<C:ConfigAccess+?Sized>(config:&mut C,f:Function)->Result<[Bar;6],DiscoverError>{
    let count=match f.header&0x7f{0=>6,1=>2,_=>return Err(DiscoverError::Header)};
    let mut result=[Bar::Unused;6];let mut i=0;
    while i<count{
        let raw=config.read32(f.address,0x10+4*i as u8)?;
        if raw==0{ i+=1;continue;}
        if raw&1!=0{
            if raw&2!=0{return Err(DiscoverError::Malformed);}
            result[i]=Bar::Io{base:raw&!3};
        }else{
            let prefetchable=raw&8!=0;
            match (raw>>1)&3{
                0=>result[i]=Bar::Memory32{base:raw&!15,prefetchable},
                1=>result[i]=Bar::Below1M{base:raw&!15,prefetchable},
                2=>{
                    if i+1>=count{return Err(DiscoverError::Malformed);}
                    let hi=config.read32(f.address,0x10+4*(i as u8+1))?;
                    result[i]=Bar::Memory64{base:(u64::from(hi)<<32)|u64::from(raw&!15),prefetchable};
                    i+=1;result[i]=Bar::Continuation;
                }
                _=>return Err(DiscoverError::Malformed),
            }
        }
        i+=1;
    }Ok(result)
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Capability{pub id:u8,pub offset:u8}
/// Walk the conventional capability list, rejecting loops, invalid pointers
/// and more entries than the caller's output can hold.
pub fn capabilities<C:ConfigAccess+?Sized>(config:&mut C,f:Function,out:&mut[Capability])->Result<usize,DiscoverError>{
    if config.read32(f.address,4)?&(1<<20)==0{return Ok(0);}
    let ptr=match f.header&0x7f{0|1=>0x34,2=>0x14,_=>return Err(DiscoverError::Header)};
    let mut next=config.read32(f.address,ptr)? as u8;
    let mut visited=0u64;let mut len=0;
    while next!=0{
        if next<0x40||next&3!=0{return Err(DiscoverError::Malformed);}
        let bit=1u64<<(next/4);
        if visited&bit!=0{return Err(DiscoverError::Malformed);}visited|=bit;
        let raw=config.read32(f.address,next)?;
        if raw as u8==0xff{return Err(DiscoverError::Malformed);}
        let slot=out.get_mut(len).ok_or(DiscoverError::Capacity)?;
        *slot=Capability{id:raw as u8,offset:next};len+=1;next=(raw>>8) as u8;
    }Ok(len)
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Match{pub vendor:Option<u16>,pub device:Option<u16>,pub class:Option<u8>,pub subclass:Option<u8>,pub interface:Option<u8>}
impl Match{
    pub fn matches(self,f:Function)->bool{
        self.vendor.is_none_or(|v|v==f.vendor)&&self.device.is_none_or(|v|v==f.device)&&
        self.class.is_none_or(|v|v==f.class)&&self.subclass.is_none_or(|v|v==f.subclass)&&self.interface.is_none_or(|v|v==f.interface)
    }
}
/// Driver selection is ordered explicitly by caller, not by implicit priority.
pub fn select<'a,T>(f:Function,drivers:&'a[(Match,T)])->Option<&'a T>{
    drivers.iter().find(|(m,_)|m.matches(f)).map(|(_,d)|d)
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Bridge{pub primary:u8,pub secondary:u8,pub subordinate:u8}
pub fn bridge<C:ConfigAccess+?Sized>(config:&mut C,f:Function)->Result<Bridge,DiscoverError>{
    if f.header&0x7f!=1{return Err(DiscoverError::Header);}
    let raw=config.read32(f.address,0x18)?;
    let b=Bridge{primary:raw as u8,secondary:(raw>>8) as u8,subordinate:(raw>>16) as u8};
    if b.primary!=f.address.bus||b.secondary==0||b.secondary<=b.primary||b.secondary>b.subordinate{return Err(DiscoverError::Malformed);}
    Ok(b)
}
/// Enumerate explicitly reachable, configured PCI buses. Deduplicate buses
/// and reject bridges outside their parent's configured subordinate range.
pub fn scan_tree<C:ConfigAccess+?Sized>(config:&mut C,root:u8,mut visit:impl FnMut(Function)->bool)->Result<(),DiscoverError>{
    let mut queue=[(0u8,0u8);256];let mut seen=[false;256];let mut read=0;let mut end=1;
    queue[0]=(root,255);seen[root as usize]=true;
    while read<end{
        let (bus,limit)=queue[read];read+=1;
        // Discover a bus before reading bridge configuration, so the mutable
        // config transport is not reentered through the scan callback.
        let mut bridges=[None;256];let mut n=0;let mut stopped=false;
        super::scan(config,bus..=bus,|f|{
            if !visit(f){stopped=true;return false;}
            if f.header&0x7f==1{bridges[n]=Some(f);n+=1;}
            true
        })?;
        if stopped{return Ok(());}
        // Sibling bridges must own disjoint configured bus ranges, not
        // merely distinct secondary bus numbers. Descendants are checked
        // independently inside their parent's subordinate range.
        let mut claimed=[false;256];
        for f in bridges[..n].iter().flatten(){
            let b=bridge(config,*f)?;
            if b.subordinate>limit{return Err(DiscoverError::Malformed);}
            let range=&mut claimed[b.secondary as usize..=b.subordinate as usize];
            if range.iter().any(|v|*v){return Err(DiscoverError::Malformed);}
            range.fill(true);
            if !seen[b.secondary as usize]{
                seen[b.secondary as usize]=true;queue[end]=(b.secondary,b.subordinate);end+=1;
            }else{return Err(DiscoverError::Malformed);}
        }
    }Ok(())
}
#[cfg(test)]
mod tests{
    use super::*;
    fn address(bus:u8,device:u8)->Address{Address{bus,device,function:0}}
    fn f()->Function{Function{address:address(0,0),vendor:0x1234,device:0x5678,class:2,subclass:0,interface:0,header:0}}
    struct Fake{cycle:bool}
    impl ConfigAccess for Fake{
        fn read32(&mut self,a:Address,o:u8)->Result<u32,Error>{
            if a.function!=0||a.device!=0||a.bus>1{return Ok(u32::MAX);}
            Ok(match o{
                0=>0x5678_1234,4=>1<<20,8=>if a.bus==0{0x0604_0000}else{0x0200_0000},
                12=>if a.bus==0{0x0001_0000}else{0},
                0x10=>0x1234_000c,0x14=>1,0x18=>if a.bus==0{0x0001_0100}else{0x3001},
                0x34=>0x40,0x40=>0x4805,0x48=>if self.cycle{0x4001}else{1},_=>0
            })
        }
    }
    #[test]fn resource_decoding(){
        let mut cfg=Fake{cycle:false};let mut endpoint=f();endpoint.address=address(1,0);
        let b=bars(&mut cfg,endpoint).unwrap();
        assert_eq!(b[0],Bar::Memory64{base:0x1_1234_0000,prefetchable:true});
        assert_eq!(b[1],Bar::Continuation);assert_eq!(b[2],Bar::Io{base:0x3000});
        let mut caps=[Capability{id:0,offset:0};2];
        assert_eq!(capabilities(&mut cfg,endpoint,&mut caps),Ok(2));assert_eq!(caps[0].id,5);
        assert_eq!(capabilities(&mut cfg,endpoint,&mut caps[..1]),Err(DiscoverError::Capacity));
        cfg.cycle=true;assert_eq!(capabilities(&mut cfg,endpoint,&mut caps),Err(DiscoverError::Malformed));
    }
    #[test]fn overlapping_sibling_ranges_are_malformed(){
        struct Siblings{overlap:bool}
        impl ConfigAccess for Siblings{
            fn read32(&mut self,a:Address,o:u8)->Result<u32,Error>{
                if a.bus!=0||a.function!=0||a.device>1{return Ok(u32::MAX);}
                Ok(match o{
                    0=>0x5678_1234,8=>0x0604_0000,12=>0x0001_0000,
                    0x18 if a.device==0=>0x0003_0100,
                    0x18 if self.overlap=>0x0004_0200,
                    0x18=>0x0004_0400,
                    _=>0,
                })
            }
        }
        assert_eq!(scan_tree(&mut Siblings{overlap:true},0,|_|true),Err(DiscoverError::Malformed));
        assert_eq!(scan_tree(&mut Siblings{overlap:false},0,|_|true),Ok(()));
    }
    #[test]fn topology_and_matching(){
        let mut cfg=Fake{cycle:false};let mut buses=[0;2];let mut n=0;
        scan_tree(&mut cfg,0,|f|{buses[n]=f.address.bus;n+=1;true}).unwrap();
        assert_eq!(buses,[0,1]);assert_eq!(n,2);
        let any=Match{vendor:None,device:None,class:None,subclass:None,interface:None};
        let specific=Match{vendor:Some(0x1234),class:Some(2),..any};
        assert_eq!(select(f(),&[(specific,"net"),(any,"generic")]),Some(&"net"));
    }
}
