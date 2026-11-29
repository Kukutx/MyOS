//! Boot-level integration of the platform-independent VFS.
use heimdall_vfs::{Path,Vfs,RamFs,Error,writable::RamFsMut};
pub fn probe()->Result<(),Error>{
    let root=RamFs::new(&[])?;
    let tmp=RamFsMut::<2,32,64>::new();
    let mut vfs=Vfs::<2>::new();
    vfs.mount(Path::new("/")?,&root)?;
    vfs.mount(Path::new("/tmp")?,&tmp)?;
    let p=Path::new("/tmp/boot")?;
    vfs.create(p)?;
    let entry=vfs.next_entry(Path::new("/")?,None)?.ok_or(Error::Io)?;
    if entry.name()!="tmp"{return Err(Error::Io);}
    let entry=vfs.next_entry(Path::new("/tmp")?,None)?.ok_or(Error::Io)?;
    if entry.name()!="boot"{return Err(Error::Io);}
    vfs.write_at(p,2,b"VYOS")?;
    let mut out=[0u8;6];
    if vfs.read_at(p,0,&mut out)?!=6||&out!=b"\0\0VYOS"{return Err(Error::Io);}
    vfs.truncate(p,2)?;vfs.remove(p)?;
    if vfs.metadata(p)!=Err(Error::NotFound){return Err(Error::Io);}
    vfs.unmount(Path::new("/tmp")?)?;
    block_probe()?;
    Ok(())
}
fn block_probe()->Result<(),Error>{
    use heimdall_storage::{RamDisk,snapshot::Snapshot};
    use heimdall_vfs::{FileSystem,block::BlockFs};
    let mut bytes=[0u8;640];
    let path=Path::new("/persist")?;
    {
        let disk=RamDisk::new(&mut bytes,64).map_err(|_|Error::Io)?;
        let fs=BlockFs::<_,64,256,32,64>::open(Snapshot::new(disk,0,5).map_err(|_|Error::Io)?)?;
        fs.create(path)?;fs.write_at(path,0,b"stored")?;
    }
    let disk=RamDisk::new(&mut bytes,64).map_err(|_|Error::Io)?;
    let fs=BlockFs::<_,64,256,32,64>::open(Snapshot::new(disk,0,5).map_err(|_|Error::Io)?)?;
    let mut out=[0;6];if fs.read_at(path,0,&mut out)?!=6||&out!=b"stored"{return Err(Error::Io);}Ok(())
}
