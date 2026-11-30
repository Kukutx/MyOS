//! Read-only PCI configuration discovery independent of configuration transport.
pub mod resources;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Address{pub bus:u8,pub device:u8,pub function:u8}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Function{pub address:Address,pub vendor:u16,pub device:u16,pub class:u8,pub subclass:u8,pub interface:u8,pub header:u8}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{InvalidAddress,Io}
pub trait ConfigAccess{
    /// Aligned dword at offset 0..=252; missing function reads all ones.
    fn read32(&mut self,address:Address,offset:u8)->Result<u32,Error>;
}
fn probe<C:ConfigAccess+?Sized>(config:&mut C,address:Address)->Result<Option<Function>,Error>{
    if address.device>=32||address.function>=8{return Err(Error::InvalidAddress);}
    let id=config.read32(address,0)?;
    if id as u16==0xffff{return Ok(None);}
    let class=config.read32(address,8)?;
    let header=config.read32(address,12)?;
    // A missing function reads all ones. Do not publish a mixed record
    // when the device vanished or its vendor/device ID changed mid-probe.
    if header==u32::MAX||config.read32(address,0)?!=id{return Err(Error::Io);}
    Ok(Some(Function{address,vendor:id as u16,device:(id>>16) as u16,class:(class>>24) as u8,subclass:(class>>16) as u8,interface:(class>>8) as u8,header:(header>>16) as u8}))
}
// Resource discovery receives a public Function record, not a capability
// that pins configuration space. Revalidate the observed metadata at both
// ends of a read-only discovery operation. Identical replacements remain
// indistinguishable without a stronger transport-provided identity.
fn validate_function<C:ConfigAccess+?Sized>(config:&mut C,f:Function)->Result<(),Error>{
    if probe(config,f.address)?==Some(f){Ok(())}else{Err(Error::Io)}
}
/// Walks an explicit bus range; callback may stop enumeration by returning false.
pub fn scan<C:ConfigAccess+?Sized>(config:&mut C,buses:core::ops::RangeInclusive<u8>,mut visit:impl FnMut(Function)->bool)->Result<(),Error>{
    for bus in buses{
        for device in 0..32{
            let address=Address{bus,device,function:0};
            let Some(first)=probe(config,address)?else{continue;};
            if !visit(first){return Ok(());}
            if first.header&0x80!=0{
                for function in 1..8{
                    if let Some(f)=probe(config,Address{bus,device,function})?{if !visit(f){return Ok(());}}
                }
            }
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests{
    use super::*;
    struct Fake;
    impl ConfigAccess for Fake{
        fn read32(&mut self,a:Address,o:u8)->Result<u32,Error>{
            if a.bus!=0||a.device!=3||a.function>1{return Ok(u32::MAX);}
            Ok(match o{0=>0x1234_8086,8=>0x0200_0000,12 if a.function==0=>0x0080_0000,12=>0,_=>return Err(Error::InvalidAddress)})
        }
    }
    #[test]fn scans_multifunction(){
        let mut found=0;
        scan(&mut Fake,0..=1,|f|{assert_eq!(f.address.device,3);assert_eq!(f.address.function,found);assert_eq!(f.vendor,0x8086);assert_eq!(f.class,2);found+=1;true}).unwrap();
        assert_eq!(found,2);
    }
    #[test]fn scan_does_not_publish_a_disappearing_or_changed_function(){
        struct Changing{last:u32,ids:usize}
        impl ConfigAccess for Changing{
            fn read32(&mut self,a:Address,o:u8)->Result<u32,Error>{
                if a.device!=0||a.function!=0{return Ok(u32::MAX);}
                Ok(match o{
                    0=>{self.ids+=1;if self.ids==1{0x5678_1234}else{self.last}},
                    8=>0x0200_0000,12=>0,_=>return Err(Error::InvalidAddress),
                })
            }
        }
        for last in [u32::MAX,0x1234_5678]{
            let mut cfg=Changing{last,ids:0};let mut count=0;
            assert_eq!(scan(&mut cfg,0..=0,|_|{count+=1;true}),Err(Error::Io));
            assert_eq!(count,0);assert_eq!(cfg.ids,2);
        }
    }
    #[test]fn early_stop(){
        let mut found=0;scan(&mut Fake,0..=255,|_|{found+=1;false}).unwrap();assert_eq!(found,1);
    }
}
