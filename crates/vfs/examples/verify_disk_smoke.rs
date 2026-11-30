//! Host-side read-only validation of the disposable QEMU smoke-test image.
use std::{fs::File,io::Read};
use heimdall_storage::{RamDisk,snapshot::Snapshot,volume::{Access,Volume}};
use heimdall_vfs::{block::BlockFs,FileSystem,Path};
fn main()->Result<(),Box<dyn std::error::Error>>{
    const SIZE:usize=2*1024*1024;
    const GUARD:&[u8]=b"HEIMDALL_DISK_TEST_ONLY_OK";
    const PROOF:&[u8]=b"Heimdall disk persistence";
    let mut args=std::env::args_os().skip(1);
    let path=args.next().ok_or("missing disk image path")?;
    if args.next().is_some(){return Err("unexpected arguments".into());}
    let mut bytes=Vec::new();
    File::open(path)?.take(SIZE as u64+1).read_to_end(&mut bytes)?;
    if bytes.len()!=SIZE{return Err("incorrect smoke disk size".into());}
    let guard=&bytes[4095*512..];
    if &guard[..GUARD.len()]!=GUARD||guard[GUARD.len()..].iter().any(|b|*b!=0){
        return Err("guard sector changed".into());
    }
    if bytes[18*512..4095*512].iter().any(|b|*b!=0){return Err("write outside smoke volume".into());}
    let disk=RamDisk::new(&mut bytes,512).map_err(|e|format!("disk: {e:?}"))?;
    let volume=Volume::new(disk,0,18,Access::ReadOnly).map_err(|e|format!("volume: {e:?}"))?;
    let store=Snapshot::<_,512>::new(volume,0,9).map_err(|e|format!("snapshot: {e:?}"))?;
    let mut image=[0;4096];let mut scratch=[0;4096];
    let fs=BlockFs::<_,512,4096,64,256,_>::try_open_with_buffers(store,&mut image,&mut scratch)
        .map_err(|e|format!("host mount: {:?}",e.reason))?;
    let p=Path::new("/boot-proof").map_err(|e|format!("path: {e:?}"))?;
    let mut out=[0;PROOF.len()+1];
    let n=fs.read_at(p,0,&mut out).map_err(|e|format!("proof: {e:?}"))?;
    if n!=PROOF.len()||&out[..n]!=PROOF{return Err("proof mismatch".into());}
    println!("HEIMDALL_HOST_DISK_VERIFIED");
    Ok(())
}
