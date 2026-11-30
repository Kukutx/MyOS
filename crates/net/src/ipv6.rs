//! Allocation-free IPv6 and UDP codec. Extension headers are intentionally
//! rejected by the transport view until a bounded extension parser is provided.
use crate::{PacketError,Udp};
pub type Address=[u8;16];
pub const UDP:u8=17;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Header{pub source:Address,pub destination:Address,pub traffic_class:u8,pub flow_label:u32,pub next_header:u8,pub hop_limit:u8}
#[derive(Debug,PartialEq,Eq)]
pub struct Packet<'a>{pub header:Header,pub payload:&'a[u8]}
impl<'a> Packet<'a>{
    pub fn parse(bytes:&'a[u8])->Result<Self,PacketError>{
        if bytes.len()<40{return Err(PacketError::Truncated);}
        let word=u32::from_be_bytes(bytes[..4].try_into().unwrap());
        if word>>28!=6||bytes[7]==0{return Err(PacketError::Invalid);}
        let len=usize::from(u16::from_be_bytes([bytes[4],bytes[5]]));
        let payload=bytes.get(40..40+len).ok_or(PacketError::Truncated)?;
        if len==0&&bytes[6]==0{return Err(PacketError::Unsupported);} // jumbograms
        // No Next Header permits trailing octets within the declared
        // payload (RFC 8200); the transport view must never interpret them.
        Ok(Self{header:Header{source:bytes[8..24].try_into().unwrap(),destination:bytes[24..40].try_into().unwrap(),traffic_class:((word>>20)&255) as u8,flow_label:word&0xfffff,next_header:bytes[6],hop_limit:bytes[7]},payload})
    }
    pub fn udp(&self)->Result<Udp<'a>,PacketError>{
        if self.header.next_header!=UDP{return Err(PacketError::Unsupported);}
        let udp=Udp::parse(self.payload)?;
        if udp.payload.len()+8!=self.payload.len()||self.payload[6..8]==[0,0]||
            udp_checksum(self.header.source,self.header.destination,self.payload)!=0{return Err(PacketError::Invalid);}
        Ok(udp)
    }
}
pub fn encode<'a>(out:&'a mut[u8],header:Header,payload:&[u8])->Result<&'a[u8],PacketError>{
    if header.flow_label>0xfffff||header.hop_limit==0||payload.len()>65535||payload.is_empty()&&header.next_header==0{return Err(PacketError::Invalid);}
    let bytes=out.get_mut(..40+payload.len()).ok_or(PacketError::Truncated)?;
    let word=(6u32<<28)|(u32::from(header.traffic_class)<<20)|header.flow_label;
    bytes[..4].copy_from_slice(&word.to_be_bytes());bytes[4..6].copy_from_slice(&(payload.len() as u16).to_be_bytes());
    bytes[6]=header.next_header;bytes[7]=header.hop_limit;
    bytes[8..24].copy_from_slice(&header.source);bytes[24..40].copy_from_slice(&header.destination);bytes[40..].copy_from_slice(payload);Ok(bytes)
}
fn udp_checksum(src:Address,dst:Address,bytes:&[u8])->u16{
    let mut sum=UDP as u32+bytes.len() as u32;
    for pair in src.chunks_exact(2).chain(dst.chunks_exact(2)).chain(bytes.chunks(2)){
        sum+=u32::from(u16::from_be_bytes([pair[0],*pair.get(1).unwrap_or(&0)]));
        sum=(sum&65535)+(sum>>16);
    }
    while sum>>16!=0{sum=(sum&65535)+(sum>>16);}
    !(sum as u16)
}
pub fn encode_udp<'a>(out:&'a mut[u8],source:Address,destination:Address,source_port:u16,destination_port:u16,payload:&[u8])->Result<&'a[u8],PacketError>{
    let len=payload.len().checked_add(8).filter(|n|*n<=65535).ok_or(PacketError::Invalid)?;
    let bytes=out.get_mut(..len).ok_or(PacketError::Truncated)?;
    bytes[..2].copy_from_slice(&source_port.to_be_bytes());bytes[2..4].copy_from_slice(&destination_port.to_be_bytes());
    bytes[4..6].copy_from_slice(&(len as u16).to_be_bytes());bytes[6..8].fill(0);bytes[8..].copy_from_slice(payload);
    let sum=udp_checksum(source,destination,bytes);bytes[6..8].copy_from_slice(&if sum==0{65535}else{sum}.to_be_bytes());Ok(bytes)
}
#[cfg(test)]
mod tests{
    use super::*;
    fn header()->Header{Header{source:[1;16],destination:[2;16],traffic_class:12,flow_label:123,next_header:UDP,hop_limit:64}}
    #[test]fn roundtrip_and_checksum(){
        let h=header();let mut udp=[0;32];let data=encode_udp(&mut udp,h.source,h.destination,123,456,b"odd").unwrap();
        let mut raw=[0;80];let n=encode(&mut raw,h,data).unwrap().len();
        let p=Packet::parse(&raw[..n]).unwrap();assert_eq!(p.header,h);assert_eq!(p.udp().unwrap().payload,b"odd");
        for i in 0..n{assert!(Packet::parse(&raw[..i]).is_err());}
        raw[48]^=1;assert!(Packet::parse(&raw[..n]).unwrap().udp().is_err());raw[48]^=1;
        raw[46..48].fill(0);assert!(Packet::parse(&raw[..n]).unwrap().udp().is_err());
    }
    #[test]fn rejects_unsupported_and_invalid_headers(){
        let mut raw=[0;40];let mut h=header();h.next_header=59;encode(&mut raw,h,b"").unwrap();
        assert!(matches!(Packet::parse(&raw).unwrap().udp(),Err(PacketError::Unsupported)));
        raw[7]=0;assert!(Packet::parse(&raw).is_err());h.flow_label=1<<20;assert!(encode(&mut raw,h,b"").is_err());
    }
}
