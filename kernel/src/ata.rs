//! Legacy ATA PIO LBA28 adapter. Exclusive controller ownership required.
//! Intended for QEMU and compatible legacy IDE controllers, not AHCI/NVMe.
use core::arch::asm;
use heimdall_hal::{BlockDevice,Device,DeviceError};
const BASE:u16=0x1f0;
const CONTROL:u16=0x3f6;
const POLLS:usize=1_000_000;
pub struct Ata{sectors:u64,ready:bool,writable:bool}
impl Ata{
    /// SAFETY: caller exclusively owns the primary IDE channel on the boot CPU.
    /// writable requires explicit authorization for the entire selected disk.
    pub unsafe fn new(writable:bool)->Self{Self{sectors:0,ready:false,writable}}
    fn in8(port:u16)->u8{let value;unsafe{asm!("in al, dx",in("dx")port,out("al")value,options(nostack,preserves_flags));}value}
    fn out8(port:u16,value:u8){unsafe{asm!("out dx, al",in("dx")port,in("al")value,options(nostack,preserves_flags));}}
    fn in16()->u16{let value;unsafe{asm!("in ax, dx",in("dx")BASE,out("ax")value,options(nostack,preserves_flags));}value}
    fn out16(value:u16){unsafe{asm!("out dx, ax",in("dx")BASE,in("ax")value,options(nostack,preserves_flags));}}
    fn delay(){for _ in 0..4{Self::in8(CONTROL);}}
    fn wait(data:bool)->Result<(),DeviceError>{
        for _ in 0..POLLS{
            let s=Self::in8(BASE+7);
            if s==0||s==0xff{return Err(DeviceError::NotReady);}
            if s&0x80!=0{continue;}
            if s&0x21!=0{return Err(DeviceError::Io);}
            if (s&8!=0)==data{return Ok(());}
        }Err(DeviceError::NotReady)
    }
    fn select(index:u64,command:u8)->Result<(),DeviceError>{
        Self::wait(false)?;
        Self::out8(BASE+6,0xe0|((index>>24) as u8&15));Self::delay();
        Self::out8(BASE+1,0);Self::out8(BASE+2,1);
        Self::out8(BASE+3,index as u8);Self::out8(BASE+4,(index>>8) as u8);Self::out8(BASE+5,(index>>16) as u8);
        Self::out8(BASE+7,command);Self::delay();Self::wait(true)
    }
    fn check(&self,index:u64,len:usize)->Result<(),DeviceError>{
        if !self.ready{return Err(DeviceError::NotReady);}
        if len!=512{return Err(DeviceError::BufferTooSmall);}
        if index>=self.sectors{return Err(DeviceError::Io);}Ok(())
    }
}
impl Device for Ata{
    fn name(&self)->&str{"ata-pio-primary-master"}
    fn initialize(&mut self)->Result<(),DeviceError>{
        self.ready=false;self.sectors=0;
        Self::out8(CONTROL,2); // disable device IRQ
        Self::out8(BASE+6,0xa0);Self::delay();
        for p in 2..=5{Self::out8(BASE+p,0);}
        Self::out8(BASE+7,0xec);Self::delay();Self::wait(true)?;
        if Self::in8(BASE+4)!=0||Self::in8(BASE+5)!=0{return Err(DeviceError::Unsupported);}
        let mut words=[0u16;256];for w in &mut words{*w=Self::in16();}
        Self::delay();Self::wait(false)?;
        if words[49]&(1<<9)==0{return Err(DeviceError::Unsupported);}
        // Reject non-512-byte logical sectors, when the geometry field is valid.
        if words[106]&0xc000==0x4000 && words[106]&(1<<12)!=0{
            let n=u32::from(words[117])|(u32::from(words[118])<<16);
            if n!=256{return Err(DeviceError::Unsupported);}
        }
        let count=u64::from(words[60])|(u64::from(words[61])<<16);
        if count==0{return Err(DeviceError::Unsupported);}
        // Write path requires advertised FLUSH CACHE support.
        if self.writable && (words[83]&0xc000!=0x4000 || words[83]&(1<<12)==0){return Err(DeviceError::Unsupported);}
        self.sectors=count.min(1<<28);self.ready=true;Ok(())
    }
}
impl BlockDevice for Ata{
    fn block_size(&self)->usize{512}
    fn block_count(&self)->u64{self.sectors}
    fn read_block(&mut self,index:u64,out:&mut[u8])->Result<(),DeviceError>{
        self.check(index,out.len())?;Self::select(index,0x20)?;
        for chunk in out.chunks_exact_mut(2){chunk.copy_from_slice(&Self::in16().to_le_bytes());}
        Self::delay();Self::wait(false)
    }
    fn write_block(&mut self,index:u64,input:&[u8])->Result<(),DeviceError>{
        self.check(index,input.len())?;if !self.writable{return Err(DeviceError::Unsupported);}
        Self::select(index,0x30)?;
        for chunk in input.chunks_exact(2){Self::out16(u16::from_le_bytes([chunk[0],chunk[1]]));}
        Self::delay();Self::wait(false)
    }
    fn flush(&mut self)->Result<(),DeviceError>{
        if !self.ready{return Err(DeviceError::NotReady);}
        if !self.writable{return Err(DeviceError::Unsupported);}
        Self::wait(false)?;Self::out8(BASE+7,0xe7);Self::delay();Self::wait(false)
    }
}
#[cfg(feature="disk-smoke")]
pub struct ProbeError{stage:&'static[u8],reason:DeviceError}
#[cfg(feature="disk-smoke")]
impl ProbeError{
    fn new(stage:&'static[u8],reason:DeviceError)->Self{Self{stage,reason}}
    pub fn report(&self,serial:&mut impl heimdall_hal::Console){
        let _=serial.write(b"HEIMDALL_DISK_STAGE:");
        let _=serial.write(self.stage);
        let _=serial.write(match self.reason{
            DeviceError::NotReady=>b":NOT_READY\r\n",
            DeviceError::Unsupported=>b":UNSUPPORTED\r\n",
            DeviceError::Io=>b":IO\r\n",
            DeviceError::BufferTooSmall=>b":BUFFER\r\n",
        });
    }
}
/// Test-only path. Never called by normal kernel builds.
/// SAFETY: QEMU owns a disposable, explicitly attached primary-master disk.
#[cfg(feature="disk-smoke")]
pub unsafe fn persistence_probe()->Result<bool,ProbeError>{
    use heimdall_storage::snapshot::Snapshot;
    use heimdall_vfs::{block::BlockFs,FileSystem,Path,Error};
    let mut disk=unsafe{Ata::new(true)};
    disk.initialize().map_err(|e|ProbeError::new(b"identify",e))?;
    // Refuse anything other than the exact 2 MiB test-disk geometry.
    if disk.block_count()!=4096{return Err(ProbeError::new(b"geometry",DeviceError::Unsupported));}
    let mut sentinel=[0u8;512];
    disk.read_block(4095,&mut sentinel).map_err(|e|ProbeError::new(b"sentinel-read",e))?;
    let magic=b"HEIMDALL_DISK_TEST_ONLY_OK";
    if &sentinel[..magic.len()]!=magic || sentinel[magic.len()..].iter().any(|b|*b!=0){return Err(ProbeError::new(b"sentinel-check",DeviceError::Unsupported));}
    let store=Snapshot::<_,512>::new(disk,0,9).map_err(|_|ProbeError::new(b"snapshot",DeviceError::Io))?;
    let fs=BlockFs::<_,512,4096,64,256>::open(store).map_err(|_|ProbeError::new(b"mount",DeviceError::Io))?;
    let p=Path::new("/boot-proof").map_err(|_|ProbeError::new(b"path",DeviceError::Io))?;
    const PROOF:&[u8]=b"Heimdall disk persistence";
    match fs.metadata(p){
        Err(Error::NotFound)=>{
            fs.replace_file(p,PROOF).map_err(|_|ProbeError::new(b"publish",DeviceError::Io))?;
            Ok(false)
        }
        Ok(_)=>{
            let mut out=[0u8;PROOF.len()];
            let n=fs.read_at(p,0,&mut out).map_err(|_|ProbeError::new(b"proof-read",DeviceError::Io))?;
            if n==PROOF.len()&&out==PROOF{Ok(true)}else{Err(ProbeError::new(b"proof-check",DeviceError::Io))}
        }
        Err(_)=>Err(ProbeError::new(b"metadata",DeviceError::Io))
    }
}
