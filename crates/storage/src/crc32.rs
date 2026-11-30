const fn crc_table()->[u32;256]{
    let mut table=[0;256];let mut i=0;
    while i<256{
        let mut v=i as u32;let mut bit=0;
        while bit<8{v=(v>>1)^(0xedb88320 & 0u32.wrapping_sub(v&1));bit+=1;}
        table[i]=v;i+=1;
    }
    table
}
const CRC_TABLE:[u32;256]=crc_table();
pub(crate) fn crc_step(mut crc:u32,bytes:&[u8])->u32{
    for &b in bytes{crc=(crc>>8)^CRC_TABLE[((crc^u32::from(b))&255) as usize];}
    crc
}
pub(crate) fn crc(bytes:&[u8])->u32{!crc_step(u32::MAX,bytes)}
