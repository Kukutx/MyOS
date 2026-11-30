#![no_std]
#![forbid(unsafe_code)]
//! Zero-copy protocol views; no hardware or allocation dependency.
pub mod wire;
pub mod ipv6;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketError { Truncated, Invalid, Unsupported }

pub struct Ethernet<'a> {
    pub destination: [u8; 6],
    pub source: [u8; 6],
    pub ethertype: u16,
    pub payload: &'a [u8],
}
impl<'a> Ethernet<'a> {
    pub fn parse(b: &'a [u8]) -> Result<Self, PacketError> {
        if b.len() < 14 { return Err(PacketError::Truncated); }
        let mut destination = [0; 6];
        let mut source = [0; 6];
        destination.copy_from_slice(&b[..6]);
        source.copy_from_slice(&b[6..12]);
        Ok(Self { destination, source, ethertype: u16::from_be_bytes([b[12], b[13]]), payload: &b[14..] })
    }
}
pub struct Ipv4<'a> {
    pub source: [u8; 4],
    pub destination: [u8; 4],
    pub protocol: u8,
    pub payload: &'a [u8],
}
impl<'a> Ipv4<'a> {
    pub fn parse(b: &'a [u8]) -> Result<Self, PacketError> {
        if b.len() < 20 { return Err(PacketError::Truncated); }
        if b[0] >> 4 != 4 { return Err(PacketError::Invalid); }
        let header = usize::from(b[0] & 15) * 4;
        let total = usize::from(u16::from_be_bytes([b[2], b[3]]));
        if header < 20 || total < header { return Err(PacketError::Invalid); }
        if total > b.len() { return Err(PacketError::Truncated); }
        let fragments = u16::from_be_bytes([b[6], b[7]]);
        if fragments & 0x8000 != 0 || b[8]==0 { return Err(PacketError::Invalid); }
        if fragments & 0x3fff != 0 { return Err(PacketError::Unsupported); }
        if checksum(&b[..header]) != 0 { return Err(PacketError::Invalid); }
        ipv4_options(&b[20..header])?;
        Ok(Self {
            source: [b[12], b[13], b[14], b[15]],
            destination: [b[16], b[17], b[18], b[19]],
            protocol: b[9], payload: &b[header..total],
        })
    }
}
// Validate the entire option area, including padding. Unknown options
// with well-formed lengths can be ignored; source routing cannot, because
// this fixed transport view has no final-destination/routing semantics.
fn ipv4_options(mut bytes:&[u8])->Result<(),PacketError>{
    let mut source_route=false;
    while let Some(&kind)=bytes.first(){
        match kind{
            0=>{
                if bytes.iter().any(|&b|b!=0){return Err(PacketError::Invalid);}
                break;
            }
            1=>bytes=&bytes[1..],
            _=>{
                let len=usize::from(*bytes.get(1).ok_or(PacketError::Invalid)?);
                if len<2||len>bytes.len(){return Err(PacketError::Invalid);}
                if matches!(kind,131|137){source_route=true;}
                bytes=&bytes[len..];
            }
        }
    }
    if source_route{Err(PacketError::Unsupported)}else{Ok(())}
}
pub struct Udp<'a> {
    pub source_port: u16,
    pub destination_port: u16,
    pub payload: &'a [u8],
}
impl<'a> Udp<'a> {
    /// Structural parsing only. The caller must verify the pseudo-header checksum.
    pub fn parse(b: &'a [u8]) -> Result<Self, PacketError> {
        if b.len() < 8 { return Err(PacketError::Truncated); }
        let len = usize::from(u16::from_be_bytes([b[4], b[5]]));
        if len < 8 { return Err(PacketError::Invalid); }
        if len > b.len() { return Err(PacketError::Truncated); }
        Ok(Self {
            source_port: u16::from_be_bytes([b[0], b[1]]),
            destination_port: u16::from_be_bytes([b[2], b[3]]),
            payload: &b[8..len],
        })
    }
}
/// Incremental Internet checksum for contiguous or scatter/gather data.
/// Odd bytes carry across slice boundaries; padding occurs only at finish.
/// The running sum folds after each word, independent of total input size.
#[derive(Debug,Clone,Copy,Default)]
pub struct Checksum{sum:u32,odd:Option<u8>}
impl Checksum{
    pub const fn new()->Self{Self{sum:0,odd:None}}
    fn word(&mut self,word:u16){
        self.sum+=u32::from(word);
        self.sum=(self.sum&0xffff)+(self.sum>>16);
    }
    pub fn update(&mut self,mut bytes:&[u8]){
        if let Some(first)=self.odd{
            let Some((&second,rest))=bytes.split_first()else{return;};
            self.word(u16::from_be_bytes([first,second]));
            self.odd=None;bytes=rest;
        }
        let mut pairs=bytes.chunks_exact(2);
        for pair in &mut pairs{self.word(u16::from_be_bytes([pair[0],pair[1]]));}
        self.odd=pairs.remainder().first().copied();
    }
    pub fn finish(mut self)->u16{
        if let Some(first)=self.odd{self.word(u16::from_be_bytes([first,0]));}
        !(self.sum as u16)
    }
}
pub fn checksum(bytes: &[u8]) -> u16 {
    let mut sum=Checksum::new();sum.update(bytes);sum.finish()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checksum_is_invariant_under_arbitrary_slice_boundaries(){
        let bytes=[0x00,0x01,0xf2,0x03,0xf4,0xf5,0xf6,0xf7];
        assert_eq!(checksum(&bytes),0x220d);
        let mut data=[0u8;257];
        for (i,b) in data.iter_mut().enumerate(){*b=(i*173+91) as u8;}
        for len in [0,1,2,7,8,255,256,257]{
            let bytes=&data[..len];
            // Independent wide sum, with a single final end-around carry.
            let mut reference=bytes.chunks(2).map(|p|u64::from(u16::from_be_bytes([p[0],p.get(1).copied().unwrap_or(0)]))).sum::<u64>();
            while reference>>16!=0{reference=(reference&0xffff)+(reference>>16);}
            let expected=!(reference as u16);
            for split in 0..=len{
                let mut sum=Checksum::new();
                sum.update(&bytes[..split]);sum.update(&[]);sum.update(&bytes[split..]);
                assert_eq!(sum.finish(),expected);
            }
            let mut sum=Checksum::new();
            for byte in bytes{sum.update(core::slice::from_ref(byte));}
            assert_eq!(sum.finish(),expected);
        }
    }
    #[test]
    fn udp_bounds() {
        assert!(matches!(Udp::parse(&[0; 7]), Err(PacketError::Truncated)));
        let b = [0, 1, 0, 2, 0, 9, 0, 0, 42];
        assert_eq!(Udp::parse(&b).unwrap().payload, &[42]);
    }
    #[test]
    fn ipv4_options_are_bounded_and_source_routing_is_not_silently_ignored(){
        fn packet(options:&[u8])->[u8;60]{
            let mut b=[0u8;60];
            let n=20+options.len();
            assert!(n<=60&&n%4==0);
            b[0]=0x40|(n/4) as u8;b[3]=n as u8;b[8]=64;b[9]=17;
            b[20..n].copy_from_slice(options);
            let sum=checksum(&b[..n]);b[10..12].copy_from_slice(&sum.to_be_bytes());
            b
        }
        for options in [[1,1,0,0],[30,4,0xab,0xcd],[1,1,1,1],[0,0,0,0]]{
            let b=packet(&options);
            assert!(Ipv4::parse(&b[..24]).is_ok());
            for n in 0..24{assert!(Ipv4::parse(&b[..n]).is_err());}
        }
        for options in [[1,1,1,30],[30,0,0,0],[30,1,0,0],[30,5,0,0],[0,1,0,0]]{
            assert!(matches!(Ipv4::parse(&packet(&options)),Err(PacketError::Invalid)));
        }
        for kind in [131,137]{
            assert!(matches!(Ipv4::parse(&packet(&[kind,7,4,1,2,3,4,0])),Err(PacketError::Unsupported)));
        }
        let b=packet(&[1;40]);assert!(Ipv4::parse(&b).is_ok());
    }
    #[test]
    fn ipv4_valid_and_bad_checksum() {
        let mut b = [0u8; 20];
        b[0] = 0x45; b[3] = 20; b[8] = 64; b[9] = 17;
        let check = checksum(&b).to_be_bytes();
        b[10..12].copy_from_slice(&check);
        assert!(Ipv4::parse(&b).is_ok());
        b[8] = 63;
        assert!(matches!(Ipv4::parse(&b), Err(PacketError::Invalid)));
    }
}
