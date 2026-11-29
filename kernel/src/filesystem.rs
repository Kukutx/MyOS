//! Boot-level integration of the platform-independent VFS.
use myos_vfs::{Path,Vfs,RamFs,Error,writable::RamFsMut};
pub fn probe()->Result<(),Error>{
    let root=RamFs::new(&[])?;
    let tmp=RamFsMut::<2,32,64>::new();
    let mut vfs=Vfs::<2>::new();
    vfs.mount(Path::new("/")?,&root)?;
    vfs.mount(Path::new("/tmp")?,&tmp)?;
    let p=Path::new("/tmp/boot")?;
    vfs.create(p)?;
    vfs.write_at(p,2,b"MYOS")?;
    let mut out=[0u8;6];
    if vfs.read_at(p,0,&mut out)?!=6||&out!=b"\0\0MYOS"{return Err(Error::Io);}
    vfs.truncate(p,2)?;vfs.remove(p)?;
    if vfs.metadata(p)!=Err(Error::NotFound){return Err(Error::Io);}
    vfs.unmount(Path::new("/tmp")?)?;
    Ok(())
}
