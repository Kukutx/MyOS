//! Bounded mutable RAM filesystem with implicit directories.
use core::cell::RefCell;
use super::{Error,FileSystem,Kind,Metadata,Path,DirEntry,validate_cursor,consider_child};
struct File<const P:usize,const B:usize>{name:[u8;P],name_len:usize,bytes:[u8;B],len:usize}
impl<const P:usize,const B:usize> File<P,B>{
    fn path(&self)->Path<'_>{Path(core::str::from_utf8(&self.name[..self.name_len]).expect("validated UTF-8 path"))}
}
pub struct RamFsMut<const N:usize,const P:usize,const B:usize>{files:RefCell<[Option<File<P,B>>;N]>}
impl<const N:usize,const P:usize,const B:usize> Default for RamFsMut<N,P,B>{fn default()->Self{Self::new()}}
impl<const N:usize,const P:usize,const B:usize> RamFsMut<N,P,B>{pub const fn new()->Self{Self{files:RefCell::new([const{None};N])}}}
impl<const N:usize,const P:usize,const B:usize> FileSystem for RamFsMut<N,P,B>{
    fn metadata(&self,path:Path<'_>)->Result<Metadata,Error>{
        let files=self.files.try_borrow().map_err(|_|Error::Busy)?;
        if let Some(f)=files.iter().flatten().find(|f|f.path()==path){return Ok(Metadata{kind:Kind::File,length:f.len as u64});}
        if path.as_str()=="/"||files.iter().flatten().any(|f|f.path().relative_to(path).is_some()){return Ok(Metadata{kind:Kind::Directory,length:0});}Err(Error::NotFound)
    }
    fn next_entry(&self,path:Path<'_>,after:Option<&str>)->Result<Option<DirEntry>,Error>{
        validate_cursor(after)?;
        if self.metadata(path)?.kind!=Kind::Directory{return Err(Error::NotDirectory);}
        let files=self.files.try_borrow().map_err(|_|Error::Busy)?;
        let mut best=None;
        for f in files.iter().flatten(){
            consider_child(&mut best,path,f.path(),Metadata{kind:Kind::File,length:f.len as u64},after)?;
        }
        Ok(best)
    }
    fn create(&self,path:Path<'_>)->Result<(),Error>{
        let name=path.as_str().as_bytes();if path.as_str()=="/"{return Err(Error::InvalidPath);}if name.len()>P{return Err(Error::Capacity);}
        let mut files=self.files.try_borrow_mut().map_err(|_|Error::Busy)?;
        if files.iter().flatten().any(|f|f.path().relative_to(path).is_some()||path.relative_to(f.path()).is_some()){return Err(Error::Duplicate);}
        let slot=files.iter_mut().find(|f|f.is_none()).ok_or(Error::Capacity)?;
        let mut stored=[0;P];stored[..name.len()].copy_from_slice(name);*slot=Some(File{name:stored,name_len:name.len(),bytes:[0;B],len:0});Ok(())
    }
    fn replace_file(&self,path:Path<'_>,data:&[u8])->Result<(),Error>{
        let name=path.as_str().as_bytes();
        if path.as_str()=="/"{return Err(Error::InvalidPath);}
        if name.len()>P||data.len()>B{return Err(Error::Capacity);}
        let mut files=self.files.try_borrow_mut().map_err(|_|Error::Busy)?;
        if let Some(f)=files.iter_mut().flatten().find(|f|f.path()==path){
            f.bytes[..data.len()].copy_from_slice(data);
            f.bytes[data.len()..].fill(0);f.len=data.len();return Ok(());
        }
        if files.iter().flatten().any(|f|f.path().relative_to(path).is_some()||path.relative_to(f.path()).is_some()){return Err(Error::Duplicate);}
        let slot=files.iter_mut().find(|f|f.is_none()).ok_or(Error::Capacity)?;
        let mut stored=[0;P];stored[..name.len()].copy_from_slice(name);
        let mut bytes=[0;B];bytes[..data.len()].copy_from_slice(data);
        *slot=Some(File{name:stored,name_len:name.len(),bytes,len:data.len()});Ok(())
    }
    fn rename_file(&self,from:Path<'_>,to:Path<'_>)->Result<(),Error>{
        if from.as_str()=="/"||to.as_str()=="/"{return Err(Error::InvalidPath);}
        let name=to.as_str().as_bytes();
        if name.len()>P{return Err(Error::Capacity);}
        let mut files=self.files.try_borrow_mut().map_err(|_|Error::Busy)?;
        let index=files.iter().position(|f|f.as_ref().is_some_and(|f|f.path()==from)).ok_or_else(||
            if files.iter().flatten().any(|f|f.path().relative_to(from).is_some()){Error::NotFile}else{Error::NotFound})?;
        if from==to{return Ok(());}
        if files.iter().enumerate().any(|(i,f)|i!=index&&f.as_ref().is_some_and(|f|
            f.path().relative_to(to).is_some()||to.relative_to(f.path()).is_some())){
            return Err(Error::Duplicate);
        }
        let file=files[index].as_mut().ok_or(Error::Io)?;
        file.name.fill(0);file.name[..name.len()].copy_from_slice(name);file.name_len=name.len();Ok(())
    }
    fn remove(&self,path:Path<'_>)->Result<(),Error>{
        if self.metadata(path)?.kind!=Kind::File{return Err(Error::NotFile);}
        let mut files=self.files.try_borrow_mut().map_err(|_|Error::Busy)?;
        let f=files.iter_mut().find(|f|f.as_ref().is_some_and(|f|f.path()==path)).ok_or(Error::NotFound)?;*f=None;Ok(())
    }
    fn truncate(&self,path:Path<'_>,length:u64)->Result<(),Error>{
        if self.metadata(path)?.kind!=Kind::File{return Err(Error::NotFile);}
        let n=usize::try_from(length).ok().filter(|n|*n<=B).ok_or(Error::Capacity)?;
        let mut files=self.files.try_borrow_mut().map_err(|_|Error::Busy)?;
        let f=files.iter_mut().flatten().find(|f|f.path()==path).ok_or(Error::NotFound)?;
        let (start,end)=(n.min(f.len),n.max(f.len));f.bytes[start..end].fill(0);f.len=n;Ok(())
    }
    fn write_at(&self,path:Path<'_>,offset:u64,input:&[u8])->Result<usize,Error>{
        if self.metadata(path)?.kind!=Kind::File{return Err(Error::NotFile);}if input.is_empty(){return Ok(0);}
        let start=usize::try_from(offset).map_err(|_|Error::Capacity)?;let end=start.checked_add(input.len()).filter(|n|*n<=B).ok_or(Error::Capacity)?;
        let mut files=self.files.try_borrow_mut().map_err(|_|Error::Busy)?;
        let f=files.iter_mut().flatten().find(|f|f.path()==path).ok_or(Error::NotFound)?;
        if start>f.len{f.bytes[f.len..start].fill(0);}f.bytes[start..end].copy_from_slice(input);f.len=f.len.max(end);Ok(input.len())
    }
    fn read_at(&self,path:Path<'_>,offset:u64,out:&mut[u8])->Result<usize,Error>{
        if self.metadata(path)?.kind!=Kind::File{return Err(Error::NotFile);}
        let files=self.files.try_borrow().map_err(|_|Error::Busy)?;let f=files.iter().flatten().find(|f|f.path()==path).ok_or(Error::NotFound)?;
        if offset>=f.len as u64{return Ok(0);}let start=offset as usize;let n=out.len().min(f.len-start);out[..n].copy_from_slice(&f.bytes[start..start+n]);Ok(n)
    }
}
#[cfg(test)]
mod tests{
    use super::*;use crate::{Vfs,RamFs};
    fn p(s:&str)->Path<'_>{Path::new(s).unwrap()}
    #[test]fn writes_mount_routing_and_zero_fill(){
        let root=RamFs::new(&[]).unwrap();let ram=RamFsMut::<2,32,8>::new();let mut v=Vfs::<2>::new();v.mount(p("/"),&root).unwrap();v.mount(p("/tmp"),&ram).unwrap();
        assert_eq!(v.create(p("/a")),Err(Error::ReadOnly));v.create(p("/tmp/a")).unwrap();v.write_at(p("/tmp/a"),2,b"abc").unwrap();
        let mut out=[9;8];assert_eq!(v.read_at(p("/tmp/a"),0,&mut out),Ok(5));assert_eq!(&out[..5],b"\0\0abc");
        assert_eq!(v.write_at(p("/tmp/a"),7,b"xx"),Err(Error::Capacity));assert_eq!(v.metadata(p("/tmp/a")).unwrap().length,5);
        v.truncate(p("/tmp/a"),2).unwrap();v.truncate(p("/tmp/a"),5).unwrap();assert_eq!(v.read_at(p("/tmp/a"),0,&mut out),Ok(5));assert_eq!(&out[..5],&[0;5]);
        assert_eq!(v.remove(p("/tmp")),Err(Error::Busy));v.remove(p("/tmp/a")).unwrap();assert_eq!(v.metadata(p("/tmp/a")),Err(Error::NotFound));
    }
    #[test]fn capacity_and_conflicts(){let fs=RamFsMut::<1,16,4>::new();fs.create(p("/dir/a")).unwrap();assert_eq!(fs.create(p("/dir")),Err(Error::Duplicate));assert_eq!(fs.create(p("/b")),Err(Error::Capacity));fs.remove(p("/dir/a")).unwrap();fs.create(p("/b")).unwrap();assert_eq!(fs.read_at(p("/b"),0,&mut[0;4]),Ok(0));}
}
