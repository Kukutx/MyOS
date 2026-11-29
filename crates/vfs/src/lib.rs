#![no_std]
#![forbid(unsafe_code)]
//! Allocation-free VFS routing and reference filesystems.
pub mod writable;
pub mod block;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{InvalidPath,NotFound,NotFile,Duplicate,Capacity,Io,ReadOnly,Busy}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Kind{File,Directory}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Metadata{pub kind:Kind,pub length:u64}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Path<'a>(&'a str);
impl<'a> Path<'a>{
    pub fn new(s:&'a str)->Result<Self,Error>{
        if !s.starts_with('/') || s.len()>4096 || s.contains('\0'){return Err(Error::InvalidPath);}
        if s!="/" && s[1..].split('/').any(|p|p.is_empty()||p=="."||p==".."||p.len()>255){return Err(Error::InvalidPath);}
        Ok(Self(s))
    }
    pub fn as_str(self)->&'a str{self.0}
    fn relative_to(self,mount:Path<'_>)->Option<Self>{
        if mount.0=="/"{return Some(self);}
        if self.0==mount.0{return Some(Self("/"));}
        self.0.strip_prefix(mount.0).filter(|s|s.starts_with('/')).map(Self)
    }
}
pub trait FileSystem{
    fn metadata(&self,path:Path<'_>)->Result<Metadata,Error>;
    fn create(&self,_path:Path<'_>)->Result<(),Error>{Err(Error::ReadOnly)}
    fn remove(&self,_path:Path<'_>)->Result<(),Error>{Err(Error::ReadOnly)}
    fn truncate(&self,_path:Path<'_>,_length:u64)->Result<(),Error>{Err(Error::ReadOnly)}
    fn write_at(&self,_path:Path<'_>,_offset:u64,_input:&[u8])->Result<usize,Error>{Err(Error::ReadOnly)}
    /// Reads at most out.len() bytes; returns zero at or past EOF.
    fn read_at(&self,path:Path<'_>,offset:u64,out:&mut[u8])->Result<usize,Error>;
}
#[derive(Clone,Copy)]
struct Mount<'a>{path:Path<'a>,fs:&'a dyn FileSystem}
pub struct Vfs<'a,const N:usize>{mounts:[Option<Mount<'a>>;N]}
impl<'a,const N:usize> Default for Vfs<'a,N>{fn default()->Self{Self::new()}}
impl<'a,const N:usize> Vfs<'a,N>{
    pub const fn new()->Self{Self{mounts:[None;N]}}
    pub fn mount(&mut self,path:Path<'a>,fs:&'a dyn FileSystem)->Result<(),Error>{
        if self.mounts.iter().flatten().any(|m|m.path==path){return Err(Error::Duplicate);}
        if fs.metadata(Path("/"))?.kind!=Kind::Directory{return Err(Error::InvalidPath);}
        let slot=self.mounts.iter_mut().find(|m|m.is_none()).ok_or(Error::Capacity)?;
        *slot=Some(Mount{path,fs});Ok(())
    }
    pub fn unmount(&mut self,path:Path<'_>)->Result<(),Error>{
        let slot=self.mounts.iter_mut().find(|m|m.is_some_and(|m|m.path==path)).ok_or(Error::NotFound)?;
        *slot=None;Ok(())
    }
    fn resolve<'p>(&self,path:Path<'p>)->Result<(&'a dyn FileSystem,Path<'p>),Error>{
        self.mounts.iter().flatten().filter_map(|m|path.relative_to(m.path).map(|p|(m.path.0.len(),m.fs,p)))
            .max_by_key(|(n,_,_)|*n).map(|(_,fs,p)|(fs,p)).ok_or(Error::NotFound)
    }
    pub fn create(&self,path:Path<'_>)->Result<(),Error>{if self.mounts.iter().flatten().any(|m|m.path.relative_to(path).is_some()){return Err(Error::Busy);}let (fs,p)=self.resolve(path)?;fs.create(p)}
    pub fn remove(&self,path:Path<'_>)->Result<(),Error>{if self.mounts.iter().flatten().any(|m|m.path.relative_to(path).is_some()){return Err(Error::Busy);}let (fs,p)=self.resolve(path)?;fs.remove(p)}
    pub fn truncate(&self,path:Path<'_>,length:u64)->Result<(),Error>{let (fs,p)=self.resolve(path)?;fs.truncate(p,length)}
    pub fn write_at(&self,path:Path<'_>,offset:u64,input:&[u8])->Result<usize,Error>{let (fs,p)=self.resolve(path)?;let n=fs.write_at(p,offset,input)?;if n>input.len(){return Err(Error::Io);}Ok(n)}
    pub fn metadata(&self,path:Path<'_>)->Result<Metadata,Error>{
        let (fs,p)=self.resolve(path)?;fs.metadata(p)
    }
    pub fn read_at(&self,path:Path<'_>,offset:u64,out:&mut[u8])->Result<usize,Error>{
        let (fs,p)=self.resolve(path)?;
        let n=fs.read_at(p,offset,out)?;
        if n>out.len(){return Err(Error::Io);}Ok(n)
    }
}
pub struct Entry<'a>{pub path:Path<'a>,pub data:&'a[u8]}
pub struct RamFs<'a>{entries:&'a[Entry<'a>]}
impl<'a> RamFs<'a>{
    pub fn new(entries:&'a[Entry<'a>])->Result<Self,Error>{
        for (i,e) in entries.iter().enumerate(){
            if e.path.0=="/"{return Err(Error::InvalidPath);}
            for other in &entries[..i]{
                if e.path==other.path || e.path.relative_to(other.path).is_some() || other.path.relative_to(e.path).is_some(){return Err(Error::Duplicate);}
            }
        }
        Ok(Self{entries})
    }
}
impl FileSystem for RamFs<'_>{
    fn metadata(&self,path:Path<'_>)->Result<Metadata,Error>{
        if let Some(e)=self.entries.iter().find(|e|e.path==path){return Ok(Metadata{kind:Kind::File,length:e.data.len() as u64});}
        if path.0=="/"||self.entries.iter().any(|e|e.path.relative_to(path).is_some()){return Ok(Metadata{kind:Kind::Directory,length:0});}
        Err(Error::NotFound)
    }
    fn read_at(&self,path:Path<'_>,offset:u64,out:&mut[u8])->Result<usize,Error>{
        let Some(e)=self.entries.iter().find(|e|e.path==path)else{
            return match self.metadata(path){Ok(_)=>Err(Error::NotFile),Err(e)=>Err(e)};
        };
        if offset>=e.data.len() as u64{return Ok(0);}
        let offset=offset as usize;let n=out.len().min(e.data.len()-offset);
        out[..n].copy_from_slice(&e.data[offset..offset+n]);Ok(n)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    fn p(s:&str)->Path<'_>{Path::new(s).unwrap()}
    #[test]fn routing_and_eof(){
        let a=[Entry{path:p("/etc/config"),data:b"root"},Entry{path:p("/mnt2/file"),data:b"other"}];
        let b=[Entry{path:p("/file"),data:b"mounted"}];
        let root=RamFs::new(&a).unwrap();let nested=RamFs::new(&b).unwrap();
        let mut v=Vfs::<2>::new();v.mount(p("/"),&root).unwrap();v.mount(p("/mnt"),&nested).unwrap();
        let mut out=[0;8];assert_eq!(v.read_at(p("/mnt/file"),2,&mut out),Ok(5));assert_eq!(&out[..5],b"unted");
        assert_eq!(v.read_at(p("/mnt/file"),7,&mut out),Ok(0));
        assert_eq!(v.read_at(p("/mnt2/file"),0,&mut out),Ok(5));assert_eq!(&out[..5],b"other");
        assert_eq!(v.metadata(p("/etc")).unwrap().kind,Kind::Directory);
        v.unmount(p("/mnt")).unwrap();assert_eq!(v.metadata(p("/mnt/file")),Err(Error::NotFound));
    }
    #[test]fn rejects_ambiguous_paths_and_conflicts(){
        for s in ["a","/a/","/a//b","/a/../b","/./a","/a\0"]{assert_eq!(Path::new(s),Err(Error::InvalidPath));}
        let a=[Entry{path:p("/a"),data:b"x"},Entry{path:p("/a/b"),data:b"y"}];
        assert!(matches!(RamFs::new(&a),Err(Error::Duplicate)));
    }
}
