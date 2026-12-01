#![no_std]
#![forbid(unsafe_code)]
//! Allocation-free VFS routing and reference filesystems.
pub mod writable;
pub mod block;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Error{InvalidPath,NotFound,NotFile,Duplicate,Capacity,Io,ReadOnly,Busy,NotDirectory,Unsupported}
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
/// Owned, bounded directory entry. No reference into mutable backend storage.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct DirEntry{name:[u8;255],len:usize,pub metadata:Metadata}
fn component(s:&str)->bool{
    !s.is_empty()&&s.len()<=255&&s!="."&&s!=".."&&!s.contains('/')&&!s.contains('\0')
}
impl DirEntry{
    pub fn new(name:&str,metadata:Metadata)->Result<Self,Error>{
        if !component(name){return Err(Error::InvalidPath);}
        let mut bytes=[0;255];bytes[..name.len()].copy_from_slice(name.as_bytes());
        Ok(Self{name:bytes,len:name.len(),metadata})
    }
    pub fn name(&self)->&str{core::str::from_utf8(&self.name[..self.len]).expect("validated UTF-8")}
}
fn validate_cursor(after:Option<&str>)->Result<(),Error>{
    if after.is_some_and(|s|!component(s)){Err(Error::InvalidPath)}else{Ok(())}
}
const DIRECTORY:Metadata=Metadata{kind:Kind::Directory,length:0};
// Pick the lexicographically first immediate child strictly after the cursor.
// Directories inferred from multiple descendants collapse to one entry.
fn consider_child(best:&mut Option<DirEntry>,parent:Path<'_>,file:Path<'_>,metadata:Metadata,after:Option<&str>)->Result<(),Error>{
    let Some(relative)=file.relative_to(parent)else{return Ok(());};
    let Some(relative)=relative.as_str().strip_prefix('/')else{return Err(Error::Io);};
    if relative.is_empty(){return Ok(());}
    let (name,metadata)=match relative.split_once('/'){
        Some((name,_))=>(name,DIRECTORY),None=>(relative,metadata),
    };
    if after.is_some_and(|a|name<=a)||best.as_ref().is_some_and(|b|name>b.name()){return Ok(());}
    // On equal names a mount-derived directory takes precedence.
    if best.as_ref().is_none_or(|b|name<b.name()||metadata.kind==Kind::Directory){
        *best=Some(DirEntry::new(name,metadata)?);
    }
    Ok(())
}
pub trait FileSystem{
    fn metadata(&self,path:Path<'_>)->Result<Metadata,Error>;
    /// Return the next immediate child in UTF-8 byte order. None is EOF.
    /// The caller resumes with the previous name; no snapshot is implied.
    fn next_entry(&self,path:Path<'_>,after:Option<&str>)->Result<Option<DirEntry>,Error>{
        validate_cursor(after)?;
        if self.metadata(path)?.kind!=Kind::Directory{return Err(Error::NotDirectory);}
        Err(Error::Unsupported)
    }
    fn create(&self,_path:Path<'_>)->Result<(),Error>{Err(Error::ReadOnly)}
    /// Create or replace a complete file in one backend transaction. A backend
    /// that cannot provide this operation must not emulate it as create+write.
    fn replace_file(&self,_path:Path<'_>,_data:&[u8])->Result<(),Error>{Err(Error::Unsupported)}
    /// Atomically move a regular file to an unused path within this backend.
    /// No replacement, directory moves, or copy-and-delete emulation.
    /// Moving an existing file to its own path is a successful no-op.
    fn rename_file(&self,_from:Path<'_>,_to:Path<'_>)->Result<(),Error>{Err(Error::Unsupported)}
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
    // Missing directories are permitted as virtual mount points, but a
    // regular file must never be treated as a directory or hidden by a mount.
    fn validate_mount_path(fs:&dyn FileSystem,path:Path<'_>)->Result<(),Error>{
        let mut part=path.0;
        loop{
            match fs.metadata(Path(part)){
                Ok(m) if m.kind==Kind::Directory=>{},
                Ok(_)=>return Err(Error::NotFile),
                Err(Error::NotFound)=>{},
                Err(e)=>return Err(e),
            }
            if part=="/"{break;}
            let end=part.rfind('/').ok_or(Error::InvalidPath)?;
            part=if end==0{"/"}else{&part[..end]};
        }
        Ok(())
    }
    pub fn mount(&mut self,path:Path<'a>,fs:&'a dyn FileSystem)->Result<(),Error>{
        if self.mounts.iter().flatten().any(|m|m.path==path){return Err(Error::Duplicate);}
        // Local admission failures must not invoke a candidate or existing
        // backend. In particular a full table cannot publish a mount.
        let slot=self.mounts.iter().position(Option::is_none).ok_or(Error::Capacity)?;
        if fs.metadata(Path("/"))?.kind!=Kind::Directory{return Err(Error::InvalidPath);}
        if let Ok((parent,relative))=self.resolve(path){Self::validate_mount_path(parent,relative)?;}
        // Mounting a parent after its children must preserve the same
        // hierarchy; only check children directly covered by the new mount.
        for child in self.mounts.iter().flatten(){
            if let Some(relative)=child.path.relative_to(path){
                let intervening=self.mounts.iter().flatten().any(|m|
                    m.path!=child.path && m.path.relative_to(path).is_some() &&
                    child.path.relative_to(m.path).is_some());
                if !intervening{Self::validate_mount_path(fs,relative)?;}
            }
        }
        self.mounts[slot]=Some(Mount{path,fs});Ok(())
    }
    pub fn unmount(&mut self,path:Path<'_>)->Result<(),Error>{
        if !self.mounts.iter().flatten().any(|m|m.path==path){return Err(Error::NotFound);}
        if self.mounts.iter().flatten().any(|m|m.path!=path&&m.path.relative_to(path).is_some()){return Err(Error::Busy);}
        let slot=self.mounts.iter_mut().find(|m|m.is_some_and(|m|m.path==path)).ok_or(Error::NotFound)?;
        *slot=None;Ok(())
    }
    fn resolve_mount<'p>(&self,path:Path<'p>)->Result<(Mount<'a>,Path<'p>),Error>{
        self.mounts.iter().flatten().filter_map(|m|path.relative_to(m.path).map(|p|(*m,p)))
            .max_by_key(|(m,_)|m.path.0.len()).ok_or(Error::NotFound)
    }
    fn resolve<'p>(&self,path:Path<'p>)->Result<(&'a dyn FileSystem,Path<'p>),Error>{
        let (mount,relative)=self.resolve_mount(path)?;Ok((mount.fs,relative))
    }
    // Protect mount points and their ancestors in both the visible
    // namespace and the backend namespace. Another mount of the same
    // backend must not create a file over an implicit mount directory.
    fn protected(&self,path:Path<'_>)->bool{
        if self.mounts.iter().flatten().any(|m|m.path.relative_to(path).is_some()){return true;}
        let Ok((fs,relative))=self.resolve(path)else{return false;};
        for child in self.mounts.iter().flatten(){
            let parent=self.mounts.iter().flatten().filter(|m|
                m.path!=child.path&&child.path.relative_to(m.path).is_some())
                .max_by_key(|m|m.path.0.len());
            if let Some(parent)=parent{
                // Compare backing object addresses, not vtable addresses.
                // Distinct zero-sized backends can alias conservatively.
                if core::ptr::addr_eq(fs,parent.fs)&&child.path.relative_to(parent.path)
                    .is_some_and(|p|p.relative_to(relative).is_some()){return true;}
            }
        }
        false
    }
    pub fn create(&self,path:Path<'_>)->Result<(),Error>{if self.protected(path){return Err(Error::Busy);}let (fs,p)=self.resolve(path)?;fs.create(p)}
    pub fn remove(&self,path:Path<'_>)->Result<(),Error>{if self.protected(path){return Err(Error::Busy);}let (fs,p)=self.resolve(path)?;fs.remove(p)}
    pub fn replace_file(&self,path:Path<'_>,data:&[u8])->Result<(),Error>{
        if self.protected(path){return Err(Error::Busy);}
        let (fs,p)=self.resolve(path)?;fs.replace_file(p,data)
    }
    /// File moves are restricted to one mounted namespace, even when two
    /// mounts reference the same backend. Never move a mount or its ancestor.
    pub fn rename_file(&self,from:Path<'_>,to:Path<'_>)->Result<(),Error>{
        if self.protected(from)||self.protected(to){return Err(Error::Busy);}
        let (source,a)=self.resolve_mount(from)?;
        let (target,b)=self.resolve_mount(to)?;
        if source.path!=target.path{return Err(Error::Unsupported);}
        source.fs.rename_file(a,b)
    }
    // A strict ancestor of a mount exists in the VFS namespace even when
    // no underlying filesystem contains a directory entry for it.
    fn virtual_directory(&self,path:Path<'_>)->bool{
        !self.mounts.iter().flatten().any(|m|m.path==path)&&
        self.mounts.iter().flatten().any(|m|m.path.relative_to(path).is_some())
    }
    pub fn truncate(&self,path:Path<'_>,length:u64)->Result<(),Error>{if self.virtual_directory(path){return Err(Error::NotFile);}let (fs,p)=self.resolve(path)?;fs.truncate(p,length)}
    pub fn write_at(&self,path:Path<'_>,offset:u64,input:&[u8])->Result<usize,Error>{if self.virtual_directory(path){return Err(Error::NotFile);}let (fs,p)=self.resolve(path)?;let n=fs.write_at(p,offset,input)?;if n>input.len(){return Err(Error::Io);}Ok(n)}
    pub fn metadata(&self,path:Path<'_>)->Result<Metadata,Error>{
        if self.virtual_directory(path){return Ok(Metadata{kind:Kind::Directory,length:0});}
        let (fs,p)=self.resolve(path)?;fs.metadata(p)
    }
    /// Merge the backing directory and mount-derived children without
    /// exposing mount table indices or backend-specific record ordering.
    pub fn next_entry(&self,path:Path<'_>,after:Option<&str>)->Result<Option<DirEntry>,Error>{
        validate_cursor(after)?;
        let virtual_dir=self.virtual_directory(path);
        let mut best=None;
        // Resolve once and validate the covering backend once. A virtual
        // directory without a covering backend still has mount children.
        match self.resolve(path){
            Ok((fs,relative))=>match fs.metadata(relative){
                Ok(m) if m.kind==Kind::Directory=>{
                    best=fs.next_entry(relative,after)?;
                    if best.as_ref().is_some_and(|b|after.is_some_and(|a|b.name()<=a)){return Err(Error::Io);}
                }
                Err(Error::NotFound) if virtual_dir=>{},
                Ok(_)=>return Err(Error::NotDirectory),
                Err(e)=>return Err(e),
            },
            Err(Error::NotFound) if virtual_dir=>{},
            Err(e)=>return Err(e),
        }
        for mount in self.mounts.iter().flatten(){
            consider_child(&mut best,path,mount.path,DIRECTORY,after)?;
        }
        Ok(best)
    }
    pub fn read_at(&self,path:Path<'_>,offset:u64,out:&mut[u8])->Result<usize,Error>{
        if self.virtual_directory(path){return Err(Error::NotFile);}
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
    fn next_entry(&self,path:Path<'_>,after:Option<&str>)->Result<Option<DirEntry>,Error>{
        validate_cursor(after)?;
        if self.metadata(path)?.kind!=Kind::Directory{return Err(Error::NotDirectory);}
        let mut best=None;
        for e in self.entries{
            consider_child(&mut best,path,e.path,Metadata{kind:Kind::File,length:e.data.len() as u64},after)?;
        }
        Ok(best)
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
    #[test]fn rejected_mount_admission_does_not_invoke_backends(){
        use core::cell::Cell;
        struct Counted{calls:Cell<usize>,fail:bool}
        impl FileSystem for Counted{
            fn metadata(&self,_:Path<'_>)->Result<Metadata,Error>{
                self.calls.set(self.calls.get()+1);
                if self.fail{Err(Error::Io)}else{Ok(DIRECTORY)}
            }
            fn read_at(&self,_:Path<'_>,_:u64,_:&mut[u8])->Result<usize,Error>{Err(Error::NotFile)}
        }
        let root=Counted{calls:Cell::new(0),fail:false};
        let candidate=Counted{calls:Cell::new(0),fail:true};
        let mut zero=Vfs::<0>::new();
        assert_eq!(zero.mount(p("/"),&candidate),Err(Error::Capacity));
        let mut v=Vfs::<1>::new();
        v.mount(p("/"),&root).unwrap();
        let initial=root.calls.get();
        assert_eq!(v.mount(p("/"),&candidate),Err(Error::Duplicate));
        assert_eq!(v.mount(p("/child"),&candidate),Err(Error::Capacity));
        assert_eq!(root.calls.get(),initial);
        assert_eq!(candidate.calls.get(),0);
        v.unmount(p("/")).unwrap();
        assert_eq!(v.mount(p("/"),&candidate),Err(Error::Io));
        assert_eq!(candidate.calls.get(),1);
        assert_eq!(v.metadata(p("/")),Err(Error::NotFound));
        v.mount(p("/"),&root).unwrap();
    }
    #[test]fn file_moves_are_atomic_within_a_single_mount(){
        fn exercise(fs:&dyn FileSystem){
            fs.replace_file(p("/a"),b"first").unwrap();
            fs.replace_file(p("/dir/b"),b"second").unwrap();
            // The test backends have no spare file record.
            assert_eq!(fs.rename_file(p("/a"),p("/dir/b")),Err(Error::Duplicate));
            assert_eq!(fs.rename_file(p("/a"),p("/dir")),Err(Error::Duplicate));
            assert_eq!(fs.rename_file(p("/a"),p("/dir/b/c")),Err(Error::Duplicate));
            assert_eq!(fs.rename_file(p("/dir"),p("/x")),Err(Error::NotFile));
            assert_eq!(fs.rename_file(p("/missing"),p("/x")),Err(Error::NotFound));
            assert_eq!(fs.rename_file(p("/a"),p("/a")),Ok(()));
            assert_eq!(fs.rename_file(p("/a"),p("/")),Err(Error::InvalidPath));
            assert_eq!(fs.rename_file(p("/a"),p("/new/a")),Ok(()));
            assert_eq!(fs.metadata(p("/a")),Err(Error::NotFound));
            let mut out=[0;8];assert_eq!(fs.read_at(p("/new/a"),0,&mut out),Ok(5));
            assert_eq!(&out[..5],b"first");
            assert_eq!(fs.next_entry(p("/new"),None).unwrap().unwrap().name(),"a");
            assert_eq!(fs.metadata(p("/dir/b")).unwrap().length,6);
        }
        let ram=writable::RamFsMut::<2,32,64>::new();exercise(&ram);
        let mut bytes=[0;640];
        let store=heimdall_storage::snapshot::Snapshot::<_,64>::new(heimdall_storage::RamDisk::new(&mut bytes,64).unwrap(),0,5).unwrap();
        let fs=block::BlockFs::<_,64,256,32,64>::open(store).unwrap();
        exercise(&fs);
        let mut v=Vfs::<3>::new();
        v.mount(p("/"),&ram).unwrap();v.mount(p("/alias"),&ram).unwrap();
        v.mount(p("/virtual/child"),&fs).unwrap();
        assert_eq!(v.rename_file(p("/new/a"),p("/alias/x")),Err(Error::Unsupported));
        assert_eq!(v.rename_file(p("/new/a"),p("/virtual")),Err(Error::Busy));
        assert_eq!(v.rename_file(p("/virtual"),p("/x")),Err(Error::Busy));
        assert_eq!(v.rename_file(p("/new/a"),p("/renamed")),Ok(()));
        assert_eq!(v.metadata(p("/alias/renamed")).unwrap().length,5);
        drop(v);let store=fs.into_store();
        let fs=block::BlockFs::<_,64,256,32,64>::open(store).unwrap();
        assert_eq!(fs.metadata(p("/a")),Err(Error::NotFound));
        let mut out=[0;8];assert_eq!(fs.read_at(p("/new/a"),0,&mut out),Ok(5));
        assert_eq!(&out[..5],b"first");
    }
    #[test]fn aliases_cannot_create_files_over_mount_ancestors(){
        let root=writable::RamFsMut::<8,64,32>::new();
        let child=RamFs::new(&[]).unwrap();
        let middle=writable::RamFsMut::<4,64,32>::new();
        let mut v=Vfs::<6>::new();
        v.mount(p("/"),&root).unwrap();
        v.mount(p("/alias"),&root).unwrap();
        v.mount(p("/virtual/child"),&child).unwrap();
        v.mount(p("/middle"),&middle).unwrap();
        v.mount(p("/middle/inner/leaf"),&child).unwrap();
        v.mount(p("/other"),&middle).unwrap();
        v.replace_file(p("/alias/source"),b"data").unwrap();
        for path in [p("/alias/virtual"),p("/alias/virtual/child")]{
            assert_eq!(v.create(path),Err(Error::Busy));
            assert_eq!(v.replace_file(path,b"x"),Err(Error::Busy));
            assert_eq!(v.rename_file(p("/alias/source"),path),Err(Error::Busy));
        }
        assert_eq!(v.create(p("/other/inner")),Err(Error::Busy));
        // A deeper mount belongs to its immediate covering backend, not
        // every ancestor filesystem. Unrelated paths remain writable.
        assert_eq!(v.create(p("/alias/middle/inner")),Ok(()));
        assert_eq!(v.create(p("/alias/virtual/sibling")),Ok(()));
        assert_eq!(v.metadata(p("/virtual")).unwrap().kind,Kind::Directory);
        assert_eq!(v.next_entry(p("/virtual"),None).unwrap().unwrap().name(),"child");
        assert_eq!(v.metadata(p("/alias/source")).unwrap().length,4);
        v.unmount(p("/virtual/child")).unwrap();
        assert_eq!(v.remove(p("/alias/virtual/sibling")),Ok(()));
        assert_eq!(v.create(p("/alias/virtual")),Ok(()));
    }
    #[test]fn directory_cursor_uses_one_router_metadata_sample_and_rejects_bad_cursors(){
        use core::cell::Cell;
        struct Counted{metadata:Cell<usize>,listing:Cell<usize>,fail:Cell<bool>,bad_cursor:Cell<bool>}
        impl FileSystem for Counted{
            fn metadata(&self,path:Path<'_>)->Result<Metadata,Error>{
                self.metadata.set(self.metadata.get()+1);
                if self.fail.get(){return Err(Error::Io);}
                match path.as_str(){
                    "/"=>Ok(DIRECTORY),
                    "/file"=>Ok(Metadata{kind:Kind::File,length:1}),
                    _=>Err(Error::NotFound),
                }
            }
            fn next_entry(&self,_:Path<'_>,after:Option<&str>)->Result<Option<DirEntry>,Error>{
                self.listing.set(self.listing.get()+1);
                if after.is_none()||self.bad_cursor.get(){Ok(Some(DirEntry::new("file",Metadata{kind:Kind::File,length:1})?))}
                else{Ok(None)}
            }
            fn read_at(&self,_:Path<'_>,_:u64,_:&mut[u8])->Result<usize,Error>{Err(Error::NotFile)}
        }
        let root=Counted{metadata:Cell::new(0),listing:Cell::new(0),fail:Cell::new(false),bad_cursor:Cell::new(false)};
        let child=RamFs::new(&[]).unwrap();
        let mut v=Vfs::<2>::new();v.mount(p("/"),&root).unwrap();v.mount(p("/virtual/child"),&child).unwrap();
        root.metadata.set(0);
        assert_eq!(v.next_entry(p("/"),None).unwrap().unwrap().name(),"file");
        assert_eq!((root.metadata.get(),root.listing.get()),(1,1));
        assert_eq!(v.next_entry(p("/virtual"),None).unwrap().unwrap().name(),"child");
        assert_eq!((root.metadata.get(),root.listing.get()),(2,1));
        assert_eq!(v.next_entry(p("/file"),None),Err(Error::NotDirectory));
        assert_eq!(v.next_entry(p("/missing"),None),Err(Error::NotFound));
        assert_eq!((root.metadata.get(),root.listing.get()),(4,1));
        assert_eq!(v.next_entry(p("/"),Some("bad/cursor")),Err(Error::InvalidPath));
        assert_eq!((root.metadata.get(),root.listing.get()),(4,1));
        root.bad_cursor.set(true);
        assert_eq!(v.next_entry(p("/"),Some("file")),Err(Error::Io));
        assert_eq!((root.metadata.get(),root.listing.get()),(5,2));
        root.fail.set(true);
        assert_eq!(v.next_entry(p("/virtual"),None),Err(Error::Io));
        assert_eq!((root.metadata.get(),root.listing.get()),(6,2));
    }
    #[test]fn directory_merge_is_sorted_unique_and_mount_aware(){
        let files=[Entry{path:p("/z"),data:b"z"},Entry{path:p("/a/y"),data:b"y"},Entry{path:p("/a/x"),data:b"x"},Entry{path:p("/m/hidden"),data:b"hidden"}];
        let root=RamFs::new(&files).unwrap();
        let other=[Entry{path:p("/visible"),data:b"v"}];
        let nested=RamFs::new(&other).unwrap();
        let empty=RamFs::new(&[]).unwrap();
        let mut v=Vfs::<3>::new();
        v.mount(p("/"),&root).unwrap();v.mount(p("/m"),&nested).unwrap();v.mount(p("/b/c"),&empty).unwrap();
        let mut cursor=None;
        for (name,kind,length) in [("a",Kind::Directory,0),("b",Kind::Directory,0),("m",Kind::Directory,0),("z",Kind::File,1)]{
            let entry=v.next_entry(p("/"),cursor).unwrap().unwrap();
            assert_eq!(entry.name(),name);assert_eq!(entry.metadata,Metadata{kind,length});cursor=Some(name);
        }
        assert_eq!(v.next_entry(p("/"),cursor),Ok(None));
        assert_eq!(v.next_entry(p("/m"),None).unwrap().unwrap().name(),"visible");
        assert_eq!(v.next_entry(p("/m"),Some("visible")),Ok(None));
        assert_eq!(v.next_entry(p("/b"),None).unwrap().unwrap().name(),"c");
        assert_eq!(v.next_entry(p("/z"),None),Err(Error::NotDirectory));
        assert_eq!(v.next_entry(p("/"),Some("a/b")),Err(Error::InvalidPath));
        assert_eq!(v.next_entry(p("/missing"),None),Err(Error::NotFound));
        let mut v=Vfs::<1>::new();v.mount(p("/b/c"),&empty).unwrap();
        assert_eq!(v.next_entry(p("/"),None).unwrap().unwrap().name(),"b");
    }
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
    #[test]fn virtual_mount_ancestors_are_directories(){
        let empty=RamFs::new(&[]).unwrap();
        let mut v=Vfs::<2>::new();v.mount(p("/a/b"),&empty).unwrap();
        for path in [p("/"),p("/a")]{
            assert_eq!(v.metadata(path),Ok(Metadata{kind:Kind::Directory,length:0}));
            assert_eq!(v.read_at(path,0,&mut[0;1]),Err(Error::NotFile));
            assert_eq!(v.write_at(path,0,b"x"),Err(Error::NotFile));
            assert_eq!(v.truncate(path,0),Err(Error::NotFile));
            assert_eq!(v.create(path),Err(Error::Busy));
            assert_eq!(v.remove(path),Err(Error::Busy));
        }
        v.mount(p("/"),&empty).unwrap();
        assert_eq!(v.metadata(p("/a")).unwrap().kind,Kind::Directory);
        v.unmount(p("/a/b")).unwrap();
        assert_eq!(v.metadata(p("/a")),Err(Error::NotFound));
    }
    #[test]fn mount_tree_rejects_file_ancestors_and_busy_unmount(){
        let files=[Entry{path:p("/file"),data:b"data"}];
        let root=RamFs::new(&files).unwrap();let empty=RamFs::new(&[]).unwrap();
        let mut v=Vfs::<3>::new();v.mount(p("/"),&root).unwrap();
        assert_eq!(v.mount(p("/file"),&empty),Err(Error::NotFile));
        assert_eq!(v.mount(p("/file/child"),&empty),Err(Error::NotFile));
        v.mount(p("/virtual"),&empty).unwrap();v.mount(p("/virtual/child"),&empty).unwrap();
        assert_eq!(v.unmount(p("/")),Err(Error::Busy));
        assert_eq!(v.unmount(p("/virtual")),Err(Error::Busy));
        v.unmount(p("/virtual/child")).unwrap();v.unmount(p("/virtual")).unwrap();
        v.unmount(p("/")).unwrap();

        v.mount(p("/file/child"),&empty).unwrap();
        assert_eq!(v.mount(p("/"),&root),Err(Error::NotFile));
        assert_eq!(v.metadata(p("/file/child")).unwrap().kind,Kind::Directory);
    }
    #[test]fn rejects_ambiguous_paths_and_conflicts(){
        for s in ["a","/a/","/a//b","/a/../b","/./a","/a\0"]{assert_eq!(Path::new(s),Err(Error::InvalidPath));}
        let a=[Entry{path:p("/a"),data:b"x"},Entry{path:p("/a/b"),data:b"y"}];
        assert!(matches!(RamFs::new(&a),Err(Error::Duplicate)));
    }
}
