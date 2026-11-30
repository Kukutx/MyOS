//! Legacy ATA PIO LBA28 adapter. Exclusive controller ownership required.
//! Intended for QEMU and compatible legacy IDE controllers, not AHCI/NVMe.
use core::arch::asm;
use heimdall_hal::{BlockDevice,Device,DeviceError};
use heimdall_identity::{Domain,Issuer};
const BASE:u16=0x1f0;
const CONTROL:u16=0x3f6;
// The initialized PIT ticks approximately every 10 ms. Sleep between
// status samples rather than burning a CPU-dependent number of I/O polls.
const WAIT_INTERVALS:usize=500;
#[derive(Clone,Copy)]
struct Fault{command:u8,lba:u64,status:u8,error:u8,phase:u8,reason:DeviceError}
pub struct Ata{sectors:u64,ready:bool,writable:bool,command:u8,lba:u64,fault:Option<Fault>,identity:Option<Domain>}
impl Ata{
    /// SAFETY: caller exclusively owns the primary IDE channel on the boot
    /// CPU, with PIT initialized, only its timer IRQ enabled, interrupts
    /// disabled between calls, and no active user context. Each busy wait
    /// may temporarily enable interrupts until the next timer tick.
    /// writable requires explicit authorization for the entire selected disk.
    pub unsafe fn new(writable:bool)->Self{Self{sectors:0,ready:false,writable,command:0,lba:u64::MAX,fault:None,identity:None}}
    fn in8(port:u16)->u8{let value;unsafe{asm!("in al, dx",in("dx")port,out("al")value,options(nostack,preserves_flags));}value}
    fn out8(port:u16,value:u8){unsafe{asm!("out dx, al",in("dx")port,in("al")value,options(nostack,preserves_flags));}}
    fn in16()->u16{let value;unsafe{asm!("in ax, dx",in("dx")BASE,out("ax")value,options(nostack,preserves_flags));}value}
    fn out16(value:u16){unsafe{asm!("out dx, ax",in("dx")BASE,in("ax")value,options(nostack,preserves_flags));}}
    fn delay(){for _ in 0..4{Self::in8(CONTROL);}}
    fn fail(&mut self,phase:u8,status:u8,reason:DeviceError)->DeviceError{
        // The error register is meaningful only with ERR set and BSY clear.
        let error=if status&0x81==1{Self::in8(BASE+1)}else{0};
        self.fault=Some(Fault{command:self.command,lba:self.lba,status,error,phase,reason});
        self.ready=false;self.identity=None;reason
    }
    fn wait(&mut self,data:bool,phase:u8)->Result<(),DeviceError>{
        let result=heimdall_hal::ata::wait_status(
            ||Self::in8(BASE+7),
            // SAFETY: Ata's construction contract guarantees an initialized
            // PIT and exclusive boot CPU. Device IRQs are disabled.
            ||unsafe{crate::interrupts::PitClock.wait_tick()},
            data,WAIT_INTERVALS,
        );
        result.map_err(|fault|self.fail(phase,fault.status,fault.reason))
    }
    fn select(&mut self,index:u64,command:u8)->Result<(),DeviceError>{
        self.command=command;self.lba=index;self.fault=None;
        self.wait(false,0)?;
        Self::out8(BASE+6,0xe0|((index>>24) as u8&15));Self::delay();
        Self::out8(BASE+1,0);Self::out8(BASE+2,1);
        Self::out8(BASE+3,index as u8);Self::out8(BASE+4,(index>>8) as u8);Self::out8(BASE+5,(index>>16) as u8);
        Self::out8(BASE+7,command);Self::delay();self.wait(true,1)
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
        self.ready=false;self.identity=None;self.sectors=0;self.command=0xec;self.lba=u64::MAX;self.fault=None;
        Self::out8(CONTROL,2); // disable device IRQ
        Self::out8(BASE+6,0xa0);Self::delay();
        for p in 2..=5{Self::out8(BASE+p,0);}
        Self::out8(BASE+7,0xec);Self::delay();self.wait(true,1)?;
        if Self::in8(BASE+4)!=0||Self::in8(BASE+5)!=0{return Err(DeviceError::Unsupported);}
        let mut words=[0u16;256];for w in &mut words{*w=Self::in16();}
        Self::delay();self.wait(false,2)?;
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
        let identity=Issuer::new().issue().map_err(|_|DeviceError::NotReady)?;
        self.sectors=count.min(1<<28);self.identity=Some(identity);self.ready=true;Ok(())
    }
}
impl BlockDevice for Ata{
    fn block_size(&self)->usize{512}
    fn block_count(&self)->u64{self.sectors}
    fn media_identity(&self)->Option<u128>{self.identity.map(Domain::token)}
    fn validate_state(&self)->Result<(),DeviceError>{if self.ready{Ok(())}else{Err(DeviceError::NotReady)}}
    fn check_write_access(&self)->Result<(),DeviceError>{if self.writable{Ok(())}else{Err(DeviceError::Unsupported)}}
    fn read_block(&mut self,index:u64,out:&mut[u8])->Result<(),DeviceError>{
        self.check(index,out.len())?;self.select(index,0x20)?;
        for chunk in out.chunks_exact_mut(2){chunk.copy_from_slice(&Self::in16().to_le_bytes());}
        Self::delay();self.wait(false,2)
    }
    fn write_block(&mut self,index:u64,input:&[u8])->Result<(),DeviceError>{
        self.check(index,input.len())?;if !self.writable{return Err(DeviceError::Unsupported);}
        self.select(index,0x30)?;
        for chunk in input.chunks_exact(2){Self::out16(u16::from_le_bytes([chunk[0],chunk[1]]));}
        Self::delay();self.wait(false,2)
    }
    fn flush(&mut self)->Result<(),DeviceError>{
        if !self.ready{return Err(DeviceError::NotReady);}
        if !self.writable{return Err(DeviceError::Unsupported);}
        self.command=0xe7;self.lba=u64::MAX;self.fault=None;
        self.wait(false,0)?;Self::out8(BASE+7,0xe7);Self::delay();self.wait(false,2)
    }
}
#[cfg(feature="disk-smoke")]
pub struct ProbeError{stage:&'static[u8],reason:DeviceError,fault:Option<Fault>}
#[cfg(feature="disk-smoke")]
impl ProbeError{
    fn new(stage:&'static[u8],reason:DeviceError)->Self{Self{stage,reason,fault:None}}
    fn with_disk(stage:&'static[u8],reason:DeviceError,disk:&Ata)->Self{
        Self{stage,reason:disk.fault.map_or(reason,|f|f.reason),fault:disk.fault}
    }
    pub fn report(&self,serial:&mut impl heimdall_hal::Console){
        let _=serial.write(b"HEIMDALL_DISK_STAGE:");
        let _=serial.write(self.stage);
        let _=serial.write(match self.reason{
            DeviceError::NotReady=>b":NOT_READY\r\n",
            DeviceError::Unsupported=>b":UNSUPPORTED\r\n",
            DeviceError::Io=>b":IO\r\n",
            DeviceError::BufferTooSmall=>b":BUFFER\r\n",
        });
        if let Some(f)=self.fault{
            let _=serial.write(b"HEIMDALL_ATA_FAULT command/lba/phase/status/error ");
            for value in [u64::from(f.command),f.lba,u64::from(f.phase),u64::from(f.status),u64::from(f.error)]{
                let mut hex=[b'0';16];
                for (i,c) in hex.iter_mut().enumerate(){*c=b"0123456789abcdef"[((value>>(60-4*i))&15) as usize];}
                let _=serial.write(&hex);let _=serial.write(b" ");
            }
            let _=serial.write(b"\r\n");
        }
    }
}
/// Test-only path. Never called by normal kernel builds.
/// SAFETY: QEMU owns a disposable, explicitly attached primary-master disk.
#[cfg(feature="disk-smoke")]
#[inline(never)]
pub unsafe fn persistence_probe()->Result<bool,ProbeError>{
    use heimdall_storage::{snapshot::{self,Snapshot},volume::{Access,Volume}};
    use heimdall_vfs::{block::{BlockFs,MountError},FileSystem,Path,Error};
    let mut disk=unsafe{Ata::new(true)};
    if disk.validate_state()!=Err(DeviceError::NotReady)||disk.media_identity().is_some(){return Err(ProbeError::new(b"initial-state",DeviceError::Io));}
    disk.initialize().map_err(|e|ProbeError::with_disk(b"identify",e,&disk))?;
    let identity=disk.media_identity().ok_or_else(||ProbeError::new(b"identity",DeviceError::NotReady))?;
    disk.initialize().map_err(|e|ProbeError::with_disk(b"reidentify",e,&disk))?;
    if disk.validate_state().is_err()||disk.media_identity().is_none_or(|id|id==identity){return Err(ProbeError::new(b"identity-reset",DeviceError::Io));}
    // Refuse anything other than the exact 2 MiB test-disk geometry.
    if disk.block_count()!=4096{return Err(ProbeError::new(b"geometry",DeviceError::Unsupported));}
    let mut sentinel=[0u8;512];
    disk.read_block(4095,&mut sentinel).map_err(|e|ProbeError::with_disk(b"sentinel-read",e,&disk))?;
    let magic=b"HEIMDALL_DISK_TEST_ONLY_OK";
    if &sentinel[..magic.len()]!=magic || sentinel[magic.len()..].iter().any(|b|*b!=0){return Err(ProbeError::new(b"sentinel-check",DeviceError::Unsupported));}
    // The test filesystem owns exactly its two nine-sector banks.
    // The sentinel and all remaining sectors are outside its address space.
    let volume=Volume::new(disk,0,18,Access::ReadWrite).map_err(|e|ProbeError::new(b"volume",e))?;
    let store=Snapshot::<_,512>::new(volume,0,9).map_err(|_|ProbeError::new(b"snapshot",DeviceError::Io))?;
    // Keep exactly two image buffers in this frame, and pass references
    // through the generic mount path rather than moving 4 KiB arrays.
    let mut image=[0u8;4096];let mut scratch=[0u8;4096];
    let fs=BlockFs::<_,512,4096,64,256,_>::try_open_with_buffers(store,&mut image,&mut scratch)
        .map_err(|failure|{
            let (stage,reason):(&'static[u8],DeviceError)=match failure.reason{
                MountError::Capacity=>(b"mount-capacity",DeviceError::Unsupported),
                MountError::Snapshot(snapshot::Error::Device(e))=>(b"mount-device",e),
                MountError::Snapshot(snapshot::Error::Corrupt)=>(b"mount-corrupt",DeviceError::Io),
                MountError::Snapshot(snapshot::Error::BufferTooSmall)=>(b"mount-buffer",DeviceError::BufferTooSmall),
                MountError::Snapshot(_)=>(b"mount-snapshot",DeviceError::Io),
                MountError::ImageLength{..}=>(b"mount-length",DeviceError::Io),
                MountError::InvalidImage=>(b"mount-image",DeviceError::Io),
            };
            let disk=failure.store.into_device().into_device();
            ProbeError::with_disk(stage,reason,&disk)
        })?;
    let p=Path::new("/boot-proof").map_err(|_|ProbeError::new(b"path",DeviceError::Io))?;
    const PROOF:&[u8]=b"Heimdall disk persistence";
    let existing=match fs.metadata(p){
        Err(Error::NotFound)=>{
            if fs.replace_file(p,PROOF).is_err(){
                let disk=fs.into_store().into_device().into_device();
                return Err(ProbeError::with_disk(b"publish",DeviceError::Io,&disk));
            }
            Ok(false)
        }
        Ok(_)=>{
            let mut out=[0u8;PROOF.len()];
            let n=fs.read_at(p,0,&mut out).map_err(|_|ProbeError::new(b"proof-read",DeviceError::Io))?;
            if n==PROOF.len()&&out==PROOF{Ok(true)}else{Err(ProbeError::new(b"proof-check",DeviceError::Io))}
        }
        Err(_)=>Err(ProbeError::new(b"metadata",DeviceError::Io))
    }?;
    // Verify the guard sector again after successful publication or read.
    let mut disk=fs.into_store().into_device().into_device();
    sentinel.fill(0);
    disk.read_block(4095,&mut sentinel).map_err(|e|ProbeError::with_disk(b"sentinel-recheck",e,&disk))?;
    if &sentinel[..magic.len()]!=magic||sentinel[magic.len()..].iter().any(|b|*b!=0){
        return Err(ProbeError::new(b"sentinel-recheck",DeviceError::Io));
    }
    Ok(existing)
}
