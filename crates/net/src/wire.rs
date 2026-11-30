//! Bounded wire-format codecs for IPv4, UDP, ARP and ICMP echo.
use crate::{checksum, Ipv4, PacketError, Udp};

fn be16(b:&[u8],i:usize)->u16{u16::from_be_bytes([b[i],b[i+1]])}
fn put16(b:&mut[u8],i:usize,v:u16){b[i..i+2].copy_from_slice(&v.to_be_bytes());}
fn udp_checksum(src:[u8;4],dst:[u8;4],bytes:&[u8])->u16{
    let mut sum=0u32;
    for pair in src.chunks_exact(2).chain(dst.chunks_exact(2)){
        sum+=u32::from(u16::from_be_bytes([pair[0],pair[1]]));
    }
    sum+=17+bytes.len() as u32;
    for pair in bytes.chunks(2){
        sum+=u32::from(u16::from_be_bytes([pair[0],*pair.get(1).unwrap_or(&0)]));
        sum=(sum&0xffff)+(sum>>16);
    }
    while sum>>16!=0{sum=(sum&0xffff)+(sum>>16);}
    !(sum as u16)
}
pub fn parse_udp<'a>(ip:&Ipv4<'a>)->Result<Udp<'a>,PacketError>{
    if ip.protocol!=17{return Err(PacketError::Unsupported);}
    let udp=Udp::parse(ip.payload)?;
    if ip.payload.len()>65515||udp.payload.len()+8!=ip.payload.len(){return Err(PacketError::Invalid);}
    // IPv4 permits a disabled UDP checksum (zero).
    if be16(ip.payload,6)!=0 && udp_checksum(ip.source,ip.destination,ip.payload)!=0{return Err(PacketError::Invalid);}
    Ok(udp)
}
pub fn encode_udp<'a>(out:&'a mut[u8],src:[u8;4],dst:[u8;4],source_port:u16,destination_port:u16,payload:&[u8])->Result<&'a[u8],PacketError>{
    let len=payload.len().checked_add(8).filter(|n|*n<=65515).ok_or(PacketError::Invalid)?;
    let b=out.get_mut(..len).ok_or(PacketError::Truncated)?;
    put16(b,0,source_port);put16(b,2,destination_port);put16(b,4,len as u16);put16(b,6,0);
    b[8..].copy_from_slice(payload);
    let c=udp_checksum(src,dst,b);put16(b,6,if c==0{0xffff}else{c});
    Ok(b)
}
#[derive(Debug,Clone,Copy)]
pub struct Ipv4Header{pub source:[u8;4],pub destination:[u8;4],pub protocol:u8,pub ttl:u8,pub identification:u16,pub dont_fragment:bool}
pub fn encode_ipv4<'a>(out:&'a mut[u8],h:Ipv4Header,payload:&[u8])->Result<&'a[u8],PacketError>{
    let len=payload.len().checked_add(20).filter(|n|*n<=65535).ok_or(PacketError::Invalid)?;
    if h.ttl==0{return Err(PacketError::Invalid);}
    let b=out.get_mut(..len).ok_or(PacketError::Truncated)?;
    b[..20].fill(0);b[0]=0x45;put16(b,2,len as u16);put16(b,4,h.identification);
    if h.dont_fragment{put16(b,6,0x4000);}
    b[8]=h.ttl;b[9]=h.protocol;b[12..16].copy_from_slice(&h.source);b[16..20].copy_from_slice(&h.destination);
    let c=checksum(&b[..20]);put16(b,10,c);b[20..].copy_from_slice(payload);Ok(b)
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum ArpOperation{Request,Reply}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Arp{pub operation:ArpOperation,pub sender_mac:[u8;6],pub sender_ip:[u8;4],pub target_mac:[u8;6],pub target_ip:[u8;4]}
impl Arp{
    pub fn parse(b:&[u8])->Result<Self,PacketError>{
        if b.len()<28{return Err(PacketError::Truncated);}
        if be16(b,0)!=1||be16(b,2)!=0x0800||b[4]!=6||b[5]!=4{return Err(PacketError::Unsupported);}
        let operation=match be16(b,6){1=>ArpOperation::Request,2=>ArpOperation::Reply,_=>return Err(PacketError::Unsupported)};
        Ok(Self{operation,sender_mac:b[8..14].try_into().unwrap(),sender_ip:b[14..18].try_into().unwrap(),target_mac:b[18..24].try_into().unwrap(),target_ip:b[24..28].try_into().unwrap()})
    }
    pub fn encode<'a>(&self,out:&'a mut[u8])->Result<&'a[u8],PacketError>{
        let b=out.get_mut(..28).ok_or(PacketError::Truncated)?;
        put16(b,0,1);put16(b,2,0x0800);b[4]=6;b[5]=4;put16(b,6,match self.operation{ArpOperation::Request=>1,ArpOperation::Reply=>2});
        b[8..14].copy_from_slice(&self.sender_mac);b[14..18].copy_from_slice(&self.sender_ip);b[18..24].copy_from_slice(&self.target_mac);b[24..28].copy_from_slice(&self.target_ip);Ok(b)
    }
}
#[derive(Debug,PartialEq,Eq)]
pub struct Echo<'a>{pub reply:bool,pub identifier:u16,pub sequence:u16,pub payload:&'a[u8]}
impl<'a> Echo<'a>{
    pub fn parse(b:&'a[u8])->Result<Self,PacketError>{
        if b.len()<8{return Err(PacketError::Truncated);}
        // This is an IPv4 ICMP message, not an arbitrary-sized buffer.
        if b.len()>65515{return Err(PacketError::Invalid);}
        if b[1]!=0||checksum(b)!=0{return Err(PacketError::Invalid);}
        let reply=match b[0]{0=>true,8=>false,_=>return Err(PacketError::Unsupported)};
        Ok(Self{reply,identifier:be16(b,4),sequence:be16(b,6),payload:&b[8..]})
    }
    pub fn encode<'b>(&self,out:&'b mut[u8])->Result<&'b[u8],PacketError>{
        let len=self.payload.len().checked_add(8).filter(|n|*n<=65515).ok_or(PacketError::Invalid)?;
        let b=out.get_mut(..len).ok_or(PacketError::Truncated)?;
        b[0]=if self.reply{0}else{8};b[1]=0;put16(b,2,0);put16(b,4,self.identifier);put16(b,6,self.sequence);b[8..].copy_from_slice(self.payload);
        let c=checksum(b);put16(b,2,c);Ok(b)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn udp_ipv4_roundtrip_and_corruption(){
        let src=[10,0,0,1];let dst=[10,0,0,2];let mut u=[0;64];let mut b=[0;128];
        let udp=encode_udp(&mut u,src,dst,1234,53,b"odd").unwrap();
        let h=Ipv4Header{source:src,destination:dst,protocol:17,ttl:64,identification:42,dont_fragment:true};
        let packet=encode_ipv4(&mut b,h,udp).unwrap();
        let ip=Ipv4::parse(packet).unwrap();assert_eq!(parse_udp(&ip).unwrap().payload,b"odd");
        let n=packet.len();b[n-1]^=1;let ip=Ipv4::parse(&b[..n]).unwrap();assert!(parse_udp(&ip).is_err());
    }
    #[test]fn echo_parser_and_encoder_share_the_ipv4_length_boundary(){
        let mut bytes=[0u8;65516];
        bytes[0]=8;
        let sum=checksum(&bytes[..65515]);
        bytes[2..4].copy_from_slice(&sum.to_be_bytes());
        assert_eq!(Echo::parse(&bytes[..65515]).unwrap().payload.len(),65507);
        bytes[2..4].fill(0);
        let sum=checksum(&bytes);bytes[2..4].copy_from_slice(&sum.to_be_bytes());
        assert_eq!(Echo::parse(&bytes),Err(PacketError::Invalid));
        let payload=[0u8;65508];
        let echo=Echo{reply:false,identifier:0,sequence:0,payload:&payload};
        assert_eq!(echo.encode(&mut bytes),Err(PacketError::Invalid));
    }
    #[test]fn arp_and_echo(){
        let a=Arp{operation:ArpOperation::Request,sender_mac:[1;6],sender_ip:[1,2,3,4],target_mac:[0;6],target_ip:[1,2,3,5]};
        let mut b=[0;32];assert_eq!(Arp::parse(a.encode(&mut b).unwrap()).unwrap(),a);
        let e=Echo{reply:false,identifier:4,sequence:9,payload:b"abc"};
        let packet=e.encode(&mut b).unwrap();assert_eq!(Echo::parse(packet).unwrap(),e);
    }
}
