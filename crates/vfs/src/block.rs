//! Small, bounded block-backed filesystem. Each mutation publishes a complete
//! checksummed image. No implicit formatting of corrupt media.
use core::{cell::{Cell,RefCell},borrow::BorrowMut};
use heimdall_hal::{BlockDevice,DeviceError};
use heimdall_storage::snapshot::{self,Snapshot};
use super::{Error,FileSystem,Kind,Metadata,Path,DirEntry,validate_cursor,consider_child};
const MAGIC:&[u8;8]=b"HMDLFS01";
const HEAD:usize=16;
const RECORD:usize=8;
fn u32_at(b:&[u8],i:usize)->usize{u32::from_le_bytes(b[i..i+4].try_into().unwrap()) as usize}
fn set(b:&mut[u8],i:usize,n:usize){b[i..i+4].copy_from_slice(&(n as u32).to_le_bytes());}
struct Inner<D,const B:usize,S>{store:Snapshot<D,B>,buffers:[S;2],active:usize,revision:snapshot::Revision,failed:Cell<bool>}
impl<D:BlockDevice,const B:usize,S> Inner<D,B,S>{
    fn check_ready(&self)->Result<(),Error>{
        if self.failed.get(){return Err(Error::Io);}
        if self.store.check_ready().is_err(){
            // Once observed invalid, do not expose the old image even if a
            // geometry-only device later reports its original geometry.
            self.failed.set(true);return Err(Error::Io);
        }
        Ok(())
    }
}
/// Mount-specific failure, preserving the underlying storage error.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum MountError{Capacity,Snapshot(snapshot::Error),ImageLength{expected:usize,actual:usize},InvalidImage}
/// Return ownership even when mounting fails. The image may have been
/// modified by a read; neither buffer is a validated filesystem image.
pub struct MountFailure<D,const B:usize,S>{
    pub reason:MountError,pub store:Snapshot<D,B>,pub image:S,pub scratch:S,
}
impl<D,const B:usize,S> core::fmt::Debug for MountFailure<D,B,S>{
    fn fmt(&self,f:&mut core::fmt::Formatter<'_>)->core::fmt::Result{
        f.debug_struct("MountFailure").field("reason",&self.reason).finish_non_exhaustive()
    }
}
/// A bounded filesystem with two interchangeable image buffers.
/// The default owns arrays; embedded callers can supply borrowed storage
/// to keep large images off a small kernel stack.
pub struct BlockFs<D,const B:usize,const I:usize,const P:usize,const F:usize,S=[u8;I]>{
    inner:RefCell<Inner<D,B,S>>,stride:usize
}
impl<D:BlockDevice,const B:usize,const I:usize,const P:usize,const F:usize> BlockFs<D,B,I,P,F>{
    pub fn open(store:Snapshot<D,B>)->Result<Self,Error>{
        Self::open_with_buffers(store,[0;I],[0;I])
    }
}
impl<D:BlockDevice,const B:usize,const I:usize,const P:usize,const F:usize,S:BorrowMut<[u8;I]>> BlockFs<D,B,I,P,F,S>{
    pub fn open_with_buffers(store:Snapshot<D,B>,image:S,scratch:S)->Result<Self,Error>{
        Self::try_open_with_buffers(store,image,scratch).map_err(|failure|match failure.reason{
            MountError::Capacity=>Error::Capacity,_=>Error::Io,
        })
    }
    /// Read-only mount attempt with detailed failure and recoverable ownership.
    pub fn try_open_with_buffers(mut store:Snapshot<D,B>,mut image:S,scratch:S)->Result<Self,MountFailure<D,B,S>>{
        let result=(||->Result<(usize,snapshot::Revision),MountError>{
            let stride=RECORD.checked_add(P).and_then(|n|n.checked_add(F)).ok_or(MountError::Capacity)?;
            if P==0||P>4096||F>u32::MAX as usize||I>65536||I<HEAD||I-HEAD<stride||I>store.capacity(){return Err(MountError::Capacity);}
            let bytes=image.borrow_mut();bytes.fill(0);
            let (length,revision)=store.load_versioned(bytes).map_err(MountError::Snapshot)?;
            match length{
                None=>{bytes[..8].copy_from_slice(MAGIC);set(bytes,8,P);set(bytes,12,F);}
                Some(n) if n==I=>{},
                Some(n)=>return Err(MountError::ImageLength{expected:I,actual:n}),
            }
            Self::validate(bytes,stride).map_err(|_|MountError::InvalidImage)?;
            Ok((stride,revision))
        })();
        let (stride,revision)=match result{Ok(n)=>n,Err(reason)=>return Err(MountFailure{reason,store,image,scratch})};
        Ok(Self{inner:RefCell::new(Inner{store,buffers:[image,scratch],active:0,revision,failed:Cell::new(false)}),stride})
    }
    pub fn into_store(self)->Snapshot<D,B>{self.inner.into_inner().store}
    fn records<'a>(&self,image:&'a[u8;I])->core::slice::ChunksExact<'a,u8>{
        image[HEAD..].chunks_exact(self.stride)
    }
    fn path(record:&[u8])->Result<Option<Path<'_>>,Error>{
        let n=u32_at(record,0);
        if n==0{return Ok(None);}
        if n>P||u32_at(record,4)>F{return Err(Error::Io);}
        let p=Path::new(core::str::from_utf8(&record[RECORD..RECORD+n]).map_err(|_|Error::Io)?).map_err(|_|Error::Io)?;
        if p.as_str()=="/"{return Err(Error::Io);}Ok(Some(p))
    }
    fn validate(image:&[u8;I],stride:usize)->Result<(),Error>{
        if &image[..8]!=MAGIC||u32_at(image,8)!=P||u32_at(image,12)!=F{return Err(Error::Io);}
        for (i,r) in image[HEAD..].chunks_exact(stride).enumerate(){
            if let Some(p)=Self::path(r)?{
                for other in image[HEAD..].chunks_exact(stride).take(i){
                    if let Some(q)=Self::path(other)?{
                        if p.relative_to(q).is_some()||q.relative_to(p).is_some(){return Err(Error::Io);}
                    }
                }
            }
        }Ok(())
    }
    fn find(&self,image:&[u8;I],path:Path<'_>)->Option<usize>{
        self.records(image).position(|r|Self::path(r).ok().flatten()==Some(path)).map(|i|HEAD+i*self.stride)
    }
    fn meta(&self,image:&[u8;I],path:Path<'_>)->Result<Metadata,Error>{
        if let Some(i)=self.find(image,path){return Ok(Metadata{kind:Kind::File,length:u32_at(image,i+4) as u64});}
        if path.as_str()=="/"||self.records(image).any(|r|Self::path(r).ok().flatten().is_some_and(|p|p.relative_to(path).is_some())){
            return Ok(Metadata{kind:Kind::Directory,length:0});
        }Err(Error::NotFound)
    }
    fn mutate<T>(&self,f:impl FnOnce(&mut[u8;I])->Result<T,Error>)->Result<T,Error>{
        let mut inner=self.inner.try_borrow_mut().map_err(|_|Error::Busy)?;
        inner.check_ready()?;
        if let Err(e)=inner.store.check_writable(){
            return Err(match e{
                snapshot::Error::Device(DeviceError::Unsupported)=>Error::ReadOnly,
                _=>Error::Io,
            });
        }
        let Inner{store,buffers,active,revision,failed}=&mut *inner;
        let (first,second)=buffers.split_at_mut(1);
        let (current,next)=if *active==0{(&first[0],&mut second[0])}else{(&second[0],&mut first[0])};
        let current:&[u8;I]=current.borrow();
        let next:&mut[u8;I]=next.borrow_mut();
        next.copy_from_slice(current);
        let value=f(next)?;
        if next!=current{
            // Arm before crossing the device boundary: a callback can panic
            // after durable publication, and a caller may catch the unwind.
            failed.set(true);
            let committed=match store.commit_if(*revision,next){
                Ok(version)=>version,
                Err(e)=>{
                // Snapshot explicitly distinguishes a read-only preflight
                // failure from an ambiguous publication. A stable device
                // error or exhausted generation before publication must
                // not poison the old image.
                // Corrupt metadata still fails closed, and unwind leaves
                // the guard armed because this branch was not reached.
                if matches!(e,snapshot::Error::Device(_)|snapshot::Error::GenerationExhausted)&&
                    !store.recovery_required()&&!store.invalidated(){
                    failed.set(false);
                    if matches!(e,snapshot::Error::Device(DeviceError::Unsupported)|snapshot::Error::GenerationExhausted){
                        return Err(Error::ReadOnly);
                    }
                }
                return Err(Error::Io);
                }
            };
            // Publish the revision with the active cache index.
            *revision=committed;
            *active=1-*active;
            failed.set(false);
        }Ok(value)
    }
    fn file_index(&self,image:&[u8;I],p:Path<'_>)->Result<usize,Error>{
        self.find(image,p).ok_or_else(||match self.meta(image,p){Ok(_)=>Error::NotFile,Err(e)=>e})
    }
}
impl<D:BlockDevice,const B:usize,const I:usize,const P:usize,const F:usize,S:BorrowMut<[u8;I]>> FileSystem for BlockFs<D,B,I,P,F,S>{
    fn metadata(&self,p:Path<'_>)->Result<Metadata,Error>{
        let inner=self.inner.try_borrow().map_err(|_|Error::Busy)?;inner.check_ready()?;self.meta(inner.buffers[inner.active].borrow(),p)
    }
    fn next_entry(&self,p:Path<'_>,after:Option<&str>)->Result<Option<DirEntry>,Error>{
        validate_cursor(after)?;
        let inner=self.inner.try_borrow().map_err(|_|Error::Busy)?;
        inner.check_ready()?;
        if self.meta(inner.buffers[inner.active].borrow(),p)?.kind!=Kind::Directory{return Err(Error::NotDirectory);}
        let mut best=None;
        for r in self.records(inner.buffers[inner.active].borrow()){
            if let Some(path)=Self::path(r)?{
                consider_child(&mut best,p,path,Metadata{kind:Kind::File,length:u32_at(r,4) as u64},after)?;
            }
        }
        Ok(best)
    }
    fn create(&self,p:Path<'_>)->Result<(),Error>{
        if p.as_str()=="/"{return Err(Error::InvalidPath);}if p.as_str().len()>P{return Err(Error::Capacity);}
        self.mutate(|image|{
            if self.records(image).any(|r|Self::path(r).ok().flatten().is_some_and(|q|p.relative_to(q).is_some()||q.relative_to(p).is_some())){return Err(Error::Duplicate);}
            let index=self.records(image).position(|r|u32_at(r,0)==0).map(|i|HEAD+i*self.stride).ok_or(Error::Capacity)?;
            let record=&mut image[index..index+self.stride];record.fill(0);
            let name=p.as_str().as_bytes();set(record,0,name.len());record[RECORD..RECORD+name.len()].copy_from_slice(name);Ok(())
        })
    }
    fn replace_file(&self,p:Path<'_>,data:&[u8])->Result<(),Error>{
        if p.as_str()=="/"{return Err(Error::InvalidPath);}
        if p.as_str().len()>P||data.len()>F{return Err(Error::Capacity);}
        self.mutate(|image|{
            let index=match self.find(image,p){
                Some(i)=>i,
                None=>{
                    if self.records(image).any(|r|Self::path(r).ok().flatten().is_some_and(|q|p.relative_to(q).is_some()||q.relative_to(p).is_some())){return Err(Error::Duplicate);}
                    self.records(image).position(|r|u32_at(r,0)==0).map(|i|HEAD+i*self.stride).ok_or(Error::Capacity)?
                }
            };
            let record=&mut image[index..index+self.stride];record.fill(0);
            let name=p.as_str().as_bytes();set(record,0,name.len());set(record,4,data.len());
            record[RECORD..RECORD+name.len()].copy_from_slice(name);
            record[RECORD+P..RECORD+P+data.len()].copy_from_slice(data);Ok(())
        })
    }
    fn rename_file(&self,from:Path<'_>,to:Path<'_>)->Result<(),Error>{
        if from.as_str()=="/"||to.as_str()=="/"{return Err(Error::InvalidPath);}
        let name=to.as_str().as_bytes();
        if name.len()>P{return Err(Error::Capacity);}
        self.mutate(|image|{
            let index=self.file_index(image,from)?;
            if from==to{return Ok(());}
            for (i,record) in self.records(image).enumerate(){
                if HEAD+i*self.stride==index{continue;}
                if Self::path(record)?.is_some_and(|p|p.relative_to(to).is_some()||to.relative_to(p).is_some()){
                    return Err(Error::Duplicate);
                }
            }
            set(image,index,name.len());
            image[index+RECORD..index+RECORD+P].fill(0);
            image[index+RECORD..index+RECORD+name.len()].copy_from_slice(name);Ok(())
        })
    }
    fn remove(&self,p:Path<'_>)->Result<(),Error>{
        self.mutate(|image|{let i=self.file_index(image,p)?;image[i..i+self.stride].fill(0);Ok(())})
    }
    fn truncate(&self,p:Path<'_>,length:u64)->Result<(),Error>{
        let n=usize::try_from(length).ok().filter(|n|*n<=F).ok_or(Error::Capacity)?;
        self.mutate(|image|{let i=self.file_index(image,p)?;let old=u32_at(image,i+4);let base=i+RECORD+P;
            image[base+n.min(old)..base+n.max(old)].fill(0);set(image,i+4,n);Ok(())})
    }
    fn write_at(&self,p:Path<'_>,offset:u64,input:&[u8])->Result<usize,Error>{
        self.mutate(|image|{let i=self.file_index(image,p)?;if input.is_empty(){return Ok(0);}
            let start=usize::try_from(offset).map_err(|_|Error::Capacity)?;
            let end=start.checked_add(input.len()).filter(|n|*n<=F).ok_or(Error::Capacity)?;
            let old=u32_at(image,i+4);let base=i+RECORD+P;
            if start>old{image[base+old..base+start].fill(0);}
            image[base+start..base+end].copy_from_slice(input);set(image,i+4,old.max(end));Ok(input.len())
        })
    }
    fn read_at(&self,p:Path<'_>,offset:u64,out:&mut[u8])->Result<usize,Error>{
        let inner=self.inner.try_borrow().map_err(|_|Error::Busy)?;inner.check_ready()?;
        let image:&[u8;I]=inner.buffers[inner.active].borrow();let i=self.file_index(image,p)?;let len=u32_at(image,i+4);
        if offset>=len as u64{return Ok(0);}let start=offset as usize;let n=out.len().min(len-start);let base=i+RECORD+P;
        out[..n].copy_from_slice(&image[base+start..base+start+n]);Ok(n)
    }
}
#[cfg(test)]
mod tests{
    use super::*;use heimdall_storage::RamDisk;
    type Fs<'a>=BlockFs<RamDisk<'a>,64,256,32,64>;
    fn p(s:&str)->Path<'_>{Path::new(s).unwrap()}
    #[test]fn persisted_images_carry_the_heimdall_format_identifier(){
        let mut bytes=[0u8;64*10];
        {let fs=Fs::open(Snapshot::new(RamDisk::new(&mut bytes,64).unwrap(),0,5).unwrap()).unwrap();fs.create(p("/a")).unwrap();}
        assert!(bytes.windows(8).any(|w|w==b"HMDLFS01"));
    }
    #[test]fn write_policy_revoked_by_scan_preserves_cache_and_allows_retry(){
        use heimdall_hal::Device;
        struct Policy<'a>{disk:RamDisk<'a>,allowed:&'a Cell<bool>,revoke:&'a Cell<bool>,writes:&'a Cell<usize>}
        impl Device for Policy<'_>{
            fn name(&self)->&str{"scan policy"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for Policy<'_>{
            fn block_size(&self)->usize{self.disk.block_size()}
            fn block_count(&self)->u64{self.disk.block_count()}
            fn media_identity(&self)->Option<u128>{self.disk.media_identity()}
            fn check_write_access(&self)->Result<(),DeviceError>{
                if self.allowed.get(){Ok(())}else{Err(DeviceError::Unsupported)}
            }
            fn read_block(&mut self,i:u64,out:&mut[u8])->Result<(),DeviceError>{
                self.disk.read_block(i,out)?;
                if self.revoke.get(){self.allowed.set(false);}
                Ok(())
            }
            fn write_block(&mut self,i:u64,data:&[u8])->Result<(),DeviceError>{
                self.writes.set(self.writes.get()+1);self.disk.write_block(i,data)
            }
            fn flush(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        let mut bytes=[0;640];let allowed=Cell::new(true);let revoke=Cell::new(false);let writes=Cell::new(0);
        let disk=Policy{disk:RamDisk::new(&mut bytes,64).unwrap(),allowed:&allowed,revoke:&revoke,writes:&writes};
        let fs=BlockFs::<_,64,256,32,64>::open(Snapshot::new(disk,0,5).unwrap()).unwrap();
        fs.replace_file(p("/a"),b"old").unwrap();
        let before=writes.get();
        revoke.set(true);
        assert_eq!(fs.replace_file(p("/a"),b"new"),Err(Error::ReadOnly));
        assert_eq!(writes.get(),before);
        let mut out=[0;3];assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(3));assert_eq!(&out,b"old");
        revoke.set(false);allowed.set(true);
        fs.replace_file(p("/a"),b"new").unwrap();
        assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(3));assert_eq!(&out,b"new");
    }
    #[test]fn cached_revision_conflict_rejects_mutation_before_any_write(){
        use heimdall_hal::Device;
        struct Fault<'a>{disk:RamDisk<'a>,corrupt:&'a Cell<bool>,writes:&'a Cell<usize>}
        impl Device for Fault<'_>{
            fn name(&self)->&str{"revision fault"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for Fault<'_>{
            fn block_size(&self)->usize{self.disk.block_size()}
            fn block_count(&self)->u64{self.disk.block_count()}
            fn media_identity(&self)->Option<u128>{self.disk.media_identity()}
            fn read_block(&mut self,i:u64,out:&mut[u8])->Result<(),DeviceError>{
                self.disk.read_block(i,out)?;
                if i==6&&self.corrupt.get(){out[0]^=1;}
                Ok(())
            }
            fn write_block(&mut self,i:u64,data:&[u8])->Result<(),DeviceError>{
                self.writes.set(self.writes.get()+1);self.disk.write_block(i,data)
            }
            fn flush(&mut self)->Result<(),DeviceError>{self.disk.flush()}
        }
        let mut bytes=[0;640];let corrupt=Cell::new(false);let writes=Cell::new(0);
        let disk=Fault{disk:RamDisk::new(&mut bytes,64).unwrap(),corrupt:&corrupt,writes:&writes};
        let fs=BlockFs::<_,64,256,32,64>::open(Snapshot::new(disk,0,5).unwrap()).unwrap();
        fs.replace_file(p("/a"),b"first").unwrap();
        fs.replace_file(p("/a"),b"second").unwrap();
        let before=writes.get();
        corrupt.set(true);
        assert_eq!(fs.replace_file(p("/a"),b"third"),Err(Error::Io));
        assert_eq!(writes.get(),before);
        assert_eq!(fs.metadata(p("/a")),Err(Error::Io));
        let store=fs.into_store();assert!(!store.recovery_required());
        let fs=BlockFs::<_,64,256,32,64>::open(store).unwrap();
        let mut out=[0;6];
        assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(5));assert_eq!(&out[..5],b"first");
    }
    #[test]fn generation_exhaustion_preserves_mounted_readability(){
        let mut bytes=[0u8;640];
        {
            let fs=Fs::open(Snapshot::new(RamDisk::new(&mut bytes,64).unwrap(),0,5).unwrap()).unwrap();
            fs.replace_file(p("/a"),b"before").unwrap();
        }
        // Construct a valid final-generation header using the existing
        // wire format. Independently compute its CRC-32 for this fixture.
        bytes[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
        let mut crc=u32::MAX;
        for &byte in &bytes[..28]{
            crc^=u32::from(byte);
            for _ in 0..8{crc=if crc&1!=0{(crc>>1)^0xedb88320}else{crc>>1};}
        }
        bytes[28..32].copy_from_slice(&(!crc).to_le_bytes());
        let before=bytes;
        {
            let fs=Fs::open(Snapshot::new(RamDisk::new(&mut bytes,64).unwrap(),0,5).unwrap()).unwrap();
            for _ in 0..2{
                assert_eq!(fs.replace_file(p("/a"),b"after"),Err(Error::ReadOnly));
                assert_eq!(fs.create(p("/new")),Err(Error::ReadOnly));
                let mut out=[0;6];
                assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(6));assert_eq!(&out,b"before");
                assert_eq!(fs.metadata(p("/a")).unwrap().length,6);
                assert_eq!(fs.next_entry(p("/"),None).unwrap().unwrap().name(),"a");
            }
            let store=fs.into_store();
            assert!(!store.recovery_required());assert!(!store.invalidated());
        }
        assert_eq!(bytes,before);
    }
    #[test]fn stable_preflight_read_error_preserves_cache_but_publication_error_retires_it(){
        use heimdall_hal::Device;
        struct FaultDisk<'a>{disk:RamDisk<'a>,read_fault:&'a Cell<bool>,write_fault:&'a Cell<bool>,writes:&'a Cell<usize>}
        impl Device for FaultDisk<'_>{
            fn name(&self)->&str{"fault disk"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for FaultDisk<'_>{
            fn block_size(&self)->usize{self.disk.block_size()}
            fn block_count(&self)->u64{self.disk.block_count()}
            fn media_identity(&self)->Option<u128>{self.disk.media_identity()}
            fn read_block(&mut self,i:u64,out:&mut[u8])->Result<(),DeviceError>{
                if self.read_fault.replace(false){return Err(DeviceError::Io);}
                self.disk.read_block(i,out)
            }
            fn write_block(&mut self,i:u64,data:&[u8])->Result<(),DeviceError>{
                self.writes.set(self.writes.get()+1);
                if self.write_fault.replace(false){return Err(DeviceError::Io);}
                self.disk.write_block(i,data)
            }
            fn flush(&mut self)->Result<(),DeviceError>{self.disk.flush()}
        }
        let mut bytes=[0u8;640];
        let read_fault=Cell::new(false);let write_fault=Cell::new(false);let writes=Cell::new(0);
        let disk=FaultDisk{disk:RamDisk::new(&mut bytes,64).unwrap(),read_fault:&read_fault,write_fault:&write_fault,writes:&writes};
        let fs=BlockFs::<_,64,256,32,64>::open(Snapshot::new(disk,0,5).unwrap()).unwrap();
        fs.replace_file(p("/a"),b"before").unwrap();
        let initial=writes.get();
        read_fault.set(true);
        assert_eq!(fs.replace_file(p("/a"),b"denied"),Err(Error::Io));
        assert_eq!(writes.get(),initial);
        let mut out=[0;6];
        assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(6));assert_eq!(&out,b"before");
        fs.replace_file(p("/a"),b"retry!").unwrap();
        assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(6));assert_eq!(&out,b"retry!");
        write_fault.set(true);
        assert_eq!(fs.replace_file(p("/a"),b"unsafe"),Err(Error::Io));
        assert_eq!(fs.read_at(p("/a"),0,&mut out),Err(Error::Io));
        assert_eq!(&out,b"retry!");
        let store=fs.into_store();assert!(store.recovery_required());
        let fs=BlockFs::<_,64,256,32,64>::open(Snapshot::new(store.into_device(),0,5).unwrap()).unwrap();
        assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(6));assert_eq!(&out,b"retry!");
    }
    #[test]fn read_only_mount_rejects_mutation_without_poisoning_reads(){
        use heimdall_storage::volume::{Volume,Access};
        let mut bytes=[0u8;640];
        let fs=Fs::open(Snapshot::new(RamDisk::new(&mut bytes,64).unwrap(),0,5).unwrap()).unwrap();
        fs.replace_file(p("/a"),b"before").unwrap();
        let disk=fs.into_store().into_device();
        let inner=Volume::new(disk,0,10,Access::ReadOnly).unwrap();
        let outer=Volume::new(inner,0,10,Access::ReadWrite).unwrap();
        let mut store=Snapshot::new(outer,0,5).unwrap();
        assert_eq!(store.commit(b"denied"),Err(snapshot::Error::Device(DeviceError::Unsupported)));
        assert!(!store.recovery_required());assert!(!store.invalidated());
        let fs=BlockFs::<_,64,256,32,64>::open(store).unwrap();
        assert_eq!(fs.create(p("/new")),Err(Error::ReadOnly));
        assert_eq!(fs.replace_file(p("/a"),b"after"),Err(Error::ReadOnly));
        assert_eq!(fs.rename_file(p("/a"),p("/a")),Err(Error::ReadOnly));
        assert_eq!(fs.write_at(p("/a"),0,b""),Err(Error::ReadOnly));
        assert_eq!(fs.remove(p("/a")),Err(Error::ReadOnly));
        assert_eq!(fs.truncate(p("/a"),0),Err(Error::ReadOnly));
        let mut out=[0;6];
        assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(6));assert_eq!(&out,b"before");
        assert_eq!(fs.metadata(p("/a")).unwrap().length,6);
        assert!(fs.next_entry(p("/"),None).unwrap().is_some());
        assert!(!fs.into_store().recovery_required());
    }
    #[test]fn mount_failure_preserves_store_and_both_buffers(){
        let mut disk=[0u8;640];
        let mut a=[0xff;256];let mut b=[0x55;256];
        let mut store=Snapshot::new(RamDisk::new(&mut disk,64).unwrap(),0,5).unwrap();
        store.commit(b"wrong-size").unwrap();
        let failure=match BlockFs::<_,64,256,32,64,_>::try_open_with_buffers(store,&mut a,&mut b){
            Err(e)=>e,Ok(_)=>panic!("unexpected mount"),
        };
        assert_eq!(failure.reason,MountError::ImageLength{expected:256,actual:10});
        let mut store=failure.store;
        assert_eq!(store.load(failure.image),Ok(Some(10)));
        assert_eq!(&failure.image[..10],b"wrong-size");
        assert_eq!(*failure.scratch,[0x55;256]);
        store.commit(&[0;256]).unwrap();
        let failure=match BlockFs::<_,64,256,32,64,_>::try_open_with_buffers(store,failure.image,failure.scratch){
            Err(e)=>e,Ok(_)=>panic!("unexpected mount"),
        };
        assert_eq!(failure.reason,MountError::InvalidImage);
        let mut store=failure.store;
        assert_eq!(store.load(failure.image),Ok(Some(256)));
        assert_eq!(*failure.image,[0;256]);
        assert_eq!(*failure.scratch,[0x55;256]);
    }
    #[test]fn cached_filesystem_access_stops_after_nested_device_state_change(){
        use heimdall_hal::{Device,DeviceError};
        use heimdall_storage::volume::{Volume,Access};
        struct Changing<'a>{disk:RamDisk<'a>,count:&'a Cell<u64>,identity:&'a Cell<Option<u128>>}
        impl Device for Changing<'_>{
            fn name(&self)->&str{"changing disk"}
            fn initialize(&mut self)->Result<(),DeviceError>{Ok(())}
        }
        impl BlockDevice for Changing<'_>{
            fn block_size(&self)->usize{self.disk.block_size()}
            fn block_count(&self)->u64{self.count.get()}
            fn media_identity(&self)->Option<u128>{self.identity.get()}
            fn read_block(&mut self,i:u64,out:&mut[u8])->Result<(),DeviceError>{self.disk.read_block(i,out)}
            fn write_block(&mut self,i:u64,data:&[u8])->Result<(),DeviceError>{self.disk.write_block(i,data)}
            fn flush(&mut self)->Result<(),DeviceError>{self.disk.flush()}
        }
        for change_identity in [false,true]{
            let mut bytes=[0u8;768];let count=Cell::new(12);let identity=Cell::new(Some(1));
            let disk=Changing{disk:RamDisk::new(&mut bytes,64).unwrap(),count:&count,identity:&identity};
            let outer=Volume::new(disk,1,11,Access::ReadWrite).unwrap();
            let inner=Volume::new(outer,0,10,Access::ReadWrite).unwrap();
            let fs=BlockFs::<_,64,256,32,64>::open(Snapshot::new(inner,0,5).unwrap()).unwrap();
            fs.replace_file(p("/a"),b"before").unwrap();
            if change_identity{identity.set(Some(2));}else{count.set(13);}
            let mut out=[0x55;6];
            assert_eq!(fs.read_at(p("/a"),0,&mut out),Err(Error::Io));assert_eq!(out,[0x55;6]);
            assert_eq!(fs.metadata(p("/a")),Err(Error::Io));
            assert_eq!(fs.next_entry(p("/"),None),Err(Error::Io));
            assert_eq!(fs.replace_file(p("/a"),b"before"),Err(Error::Io));
            assert_eq!(fs.rename_file(p("/a"),p("/a")),Err(Error::Io));
            assert_eq!(fs.write_at(p("/a"),0,b""),Err(Error::Io));
            // Geometry-only changes can disappear; the mounted cache stays
            // invalid until an explicit reopen, rather than resurrecting.
            count.set(12);
            assert_eq!(fs.read_at(p("/a"),0,&mut out),Err(Error::Io));
        }
    }
    #[test]fn caught_device_unwind_cannot_expose_stale_filesystem_cache(){
        extern crate std;
        use core::cell::Cell;
        use heimdall_hal::{Device,DeviceError};
        struct PanicDisk<'a>{disk:RamDisk<'a>,until_panic:&'a Cell<Option<usize>>}
        impl Device for PanicDisk<'_>{
            fn name(&self)->&str{"panic disk"}
            fn initialize(&mut self)->Result<(),DeviceError>{self.disk.initialize()}
        }
        impl BlockDevice for PanicDisk<'_>{
            fn block_size(&self)->usize{self.disk.block_size()}
            fn block_count(&self)->u64{self.disk.block_count()}
            fn read_block(&mut self,i:u64,out:&mut[u8])->Result<(),DeviceError>{self.disk.read_block(i,out)}
            fn write_block(&mut self,i:u64,data:&[u8])->Result<(),DeviceError>{self.disk.write_block(i,data)}
            fn flush(&mut self)->Result<(),DeviceError>{
                self.disk.flush()?;
                if let Some(n)=self.until_panic.get(){
                    if n==1{self.until_panic.set(None);panic!("device failed after flush");}
                    self.until_panic.set(Some(n-1));
                }
                Ok(())
            }
        }
        let mut bytes=[0u8;640];
        let trigger=Cell::new(None);
        let disk=PanicDisk{disk:RamDisk::new(&mut bytes,64).unwrap(),until_panic:&trigger};
        let fs=BlockFs::<_,64,256,32,64>::open(Snapshot::new(disk,0,5).unwrap()).unwrap();
        fs.replace_file(p("/a"),b"before").unwrap();
        // Panic after the final flush, when new data is already durable.
        trigger.set(Some(3));
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(||fs.replace_file(p("/a"),b"after"))).is_err());
        let mut out=[0x55;6];
        assert_eq!(fs.metadata(p("/a")),Err(Error::Io));
        assert_eq!(fs.next_entry(p("/"),None),Err(Error::Io));
        assert_eq!(fs.read_at(p("/a"),0,&mut out),Err(Error::Io));
        assert_eq!(out,[0x55;6]);
        assert_eq!(fs.replace_file(p("/a"),b"wrong"),Err(Error::Io));
        let store=fs.into_store();assert!(store.recovery_required());
        let fresh=BlockFs::<_,64,256,32,64>::open(Snapshot::new(store.into_device(),0,5).unwrap()).unwrap();
        assert_eq!(fresh.read_at(p("/a"),0,&mut out),Ok(5));
        assert_eq!(&out[..5],b"after");
        fresh.replace_file(p("/a"),b"recovered").unwrap();
    }
    #[test]fn caller_backed_images_remain_transactional_and_reopen(){
        let mut disk=[0u8;640];
        let mut a=[0xff;256];let mut b=[0x55;256];
        {
            let store=Snapshot::new(RamDisk::new(&mut disk,64).unwrap(),0,5).unwrap();
            let fs=BlockFs::<_,64,256,32,64,_>::open_with_buffers(store,&mut a,&mut b).unwrap();
            fs.create(p("/a")).unwrap();fs.write_at(p("/a"),0,b"first").unwrap();
            assert_eq!(fs.write_at(p("/a"),64,b"x"),Err(Error::Capacity));
            assert_eq!(fs.metadata(p("/a")).unwrap().length,5);
            fs.write_at(p("/a"),0,b"next!").unwrap();
            let mut out=[0;5];assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(5));
            assert_eq!(&out,b"next!");
        }
        let store=Snapshot::new(RamDisk::new(&mut disk,64).unwrap(),0,5).unwrap();
        let fs=BlockFs::<_,64,256,32,64,_>::open_with_buffers(store,&mut b,&mut a).unwrap();
        let mut out=[0;5];assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(5));assert_eq!(&out,b"next!");
    }
    #[test]fn whole_file_replacement_is_atomic_and_uses_one_generation(){
        use crate::{writable::RamFsMut,Vfs,RamFs};
        let ram=RamFsMut::<2,32,64>::new();
        let mut disk=[0u8;640];
        let block=Fs::open(Snapshot::new(RamDisk::new(&mut disk,64).unwrap(),0,5).unwrap()).unwrap();
        for fs in [&ram as &dyn FileSystem,&block]{
            fs.replace_file(p("/a"),b"before").unwrap();
            assert_eq!(fs.replace_file(p("/a/b"),b"bad"),Err(Error::Duplicate));
            assert_eq!(fs.replace_file(p("/a"),&[0;65]),Err(Error::Capacity));
            let mut out=[0;6];assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(6));assert_eq!(&out,b"before");
            fs.replace_file(p("/a"),b"new").unwrap();
            fs.replace_file(p("/a"),b"new").unwrap();
            assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(3));assert_eq!(&out[..3],b"new");
        }
        let mut store=block.into_store();
        // Creation and replacement published exactly two generations;
        // repeating identical content did not publish a third.
        let mut image=[0;256];assert_eq!(store.load(&mut image),Ok(Some(256)));
        assert_eq!(store.commit(&image),Ok(3));
        let root=RamFs::new(&[]).unwrap();
        let mut vfs=Vfs::<2>::new();vfs.mount(p("/"),&root).unwrap();vfs.mount(p("/mnt"),&ram).unwrap();
        assert_eq!(vfs.replace_file(p("/mnt"),b"bad"),Err(Error::Busy));
        assert_eq!(vfs.replace_file(p("/"),b"bad"),Err(Error::Busy));
        assert_eq!(vfs.replace_file(p("/mnt/a"),b"ok"),Ok(()));
    }
    #[test]fn directory_contract_matches_writable_ram_backend(){
        use crate::writable::RamFsMut;
        let ram=RamFsMut::<2,32,64>::new();
        let mut disk=[0u8;640];
        let block=Fs::open(Snapshot::new(RamDisk::new(&mut disk,64).unwrap(),0,5).unwrap()).unwrap();
        for fs in [&ram as &dyn FileSystem,&block]{
            fs.create(p("/z")).unwrap();fs.create(p("/a/é")).unwrap();
            fs.write_at(p("/z"),0,b"xx").unwrap();
            let a=fs.next_entry(p("/"),None).unwrap().unwrap();
            assert_eq!(a.name(),"a");assert_eq!(a.metadata.kind,Kind::Directory);
            let z=fs.next_entry(p("/"),Some(a.name())).unwrap().unwrap();
            assert_eq!(z.name(),"z");assert_eq!(z.metadata.length,2);
            assert_eq!(fs.next_entry(p("/"),Some(z.name())),Ok(None));
            assert_eq!(fs.next_entry(p("/a"),None).unwrap().unwrap().name(),"é");
            fs.remove(p("/a/é")).unwrap();
            assert_eq!(fs.next_entry(p("/a"),None),Err(Error::NotFound));
        }
    }
    #[test]fn remount_persists_mutations(){
        let mut disk=[0u8;640];
        {let fs=Fs::open(Snapshot::new(RamDisk::new(&mut disk,64).unwrap(),0,5).unwrap()).unwrap();
        fs.create(p("/a")).unwrap();fs.write_at(p("/a"),2,b"data").unwrap();fs.create(p("/dir/b")).unwrap();
        assert_eq!(fs.create(p("/c")),Err(Error::Capacity));assert_eq!(fs.write_at(p("/a"),64,b"x"),Err(Error::Capacity));}
        {let fs=Fs::open(Snapshot::new(RamDisk::new(&mut disk,64).unwrap(),0,5).unwrap()).unwrap();
        let mut out=[0;6];assert_eq!(fs.read_at(p("/a"),0,&mut out),Ok(6));assert_eq!(&out,b"\0\0data");
        fs.remove(p("/dir/b")).unwrap();fs.truncate(p("/a"),3).unwrap();}
        let fs=Fs::open(Snapshot::new(RamDisk::new(&mut disk,64).unwrap(),0,5).unwrap()).unwrap();
        assert_eq!(fs.metadata(p("/a")).unwrap().length,3);assert_eq!(fs.metadata(p("/dir/b")),Err(Error::NotFound));
    }
}
