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
        Ok(Self {
            source: [b[12], b[13], b[14], b[15]],
            destination: [b[16], b[17], b[18], b[19]],
            protocol: b[9], payload: &b[header..total],
        })
    }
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
pub fn checksum(bytes: &[u8]) -> u16 {
    let mut sum = 0u32;
    for chunk in bytes.chunks(2) {
        sum += u32::from(u16::from_be_bytes([chunk[0], *chunk.get(1).unwrap_or(&0)]));
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn udp_bounds() {
        assert!(matches!(Udp::parse(&[0; 7]), Err(PacketError::Truncated)));
        let b = [0, 1, 0, 2, 0, 9, 0, 0, 42];
        assert_eq!(Udp::parse(&b).unwrap().payload, &[42]);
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
