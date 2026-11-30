//! Version 1 of the small Heimdall reference user ABI (not Linux).
//! int 0x81; RAX number/result, RDI/RSI arguments. No native pointers in API.
pub const VERSION:u64=1;
pub const MAX_WRITE:usize=256;
pub const MAX_READ:usize=256;
pub const MAX_DESCRIPTORS:usize=4;
pub const EBADF:u64=(-9i64) as u64;
pub const EFAULT:u64=(-14i64) as u64;
pub const EINVAL:u64=(-22i64) as u64;
pub const ENOSYS:u64=(-38i64) as u64;
pub const EIO:u64=(-5i64) as u64;
pub const EAGAIN:u64=(-11i64) as u64;
pub const EACCES:u64=(-13i64) as u64;
pub const ETIMEDOUT:u64=(-110i64) as u64;
pub const MAX_SEND_GRANTS:usize=4;
pub const ENOMEM:u64=(-12i64) as u64;
pub const EEXIST:u64=(-17i64) as u64;
pub const MAX_MAP_PAGES:usize=8;
pub const USER_PAGE_SIZE:u64=4096;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Call{Version,Yield,Exit(u64),Clock,Write{address:u64,len:usize},SleepUntil(u64),Send{grant:usize,payload:u64},ReceiveUntil(u64),Map{address:u64,pages:usize},Unmap{address:u64,pages:usize},Protect{address:u64,pages:usize,writable:bool},Read{descriptor:usize,address:u64,len:usize},Close(usize),Seek{descriptor:usize,offset:u64}}
impl Call{
    pub fn decode(number:u64,first:u64,second:u64)->Result<Self,u64>{
        Self::decode_args(number,first,second,0)
    }
    pub fn decode_args(number:u64,first:u64,second:u64,third:u64)->Result<Self,u64>{
        let descriptor=||usize::try_from(first).ok().filter(|n|*n<MAX_DESCRIPTORS).ok_or(EBADF);
        Ok(match number{
            0=>Self::Version,1=>Self::Yield,2=>Self::Exit(first),3=>Self::Clock,
            4=>{
                let len=usize::try_from(second).ok().filter(|n|*n<=MAX_WRITE).ok_or(EINVAL)?;
                Self::Write{address:first,len}
            }
            5=>Self::SleepUntil(first),
            6=>Self::Send{grant:usize::try_from(first).ok().filter(|n|*n<MAX_SEND_GRANTS).ok_or(EINVAL)?,payload:second},
            7=>Self::ReceiveUntil(first),
            8..=11=>{
                let pages=usize::try_from(second).ok().filter(|n|(1..=MAX_MAP_PAGES).contains(n)).ok_or(EINVAL)?;
                if first%USER_PAGE_SIZE!=0||first.checked_add(pages as u64*USER_PAGE_SIZE).is_none(){return Err(EINVAL);}
                match number{
                    8=>Self::Map{address:first,pages},
                    9=>Self::Unmap{address:first,pages},
                    _=>Self::Protect{address:first,pages,writable:number==11},
                }
            }
            12=>Self::Read{descriptor:descriptor()?,address:second,len:usize::try_from(third).ok().filter(|n|*n<=MAX_READ).ok_or(EINVAL)?},
            13=>Self::Close(descriptor()?),
            14=>Self::Seek{descriptor:descriptor()?,offset:second},
            _=>return Err(ENOSYS),
        })
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn validates_numbers_and_full_width_arguments(){
        assert_eq!(Call::decode(0,0,0),Ok(Call::Version));
        assert_eq!(Call::decode(2,u64::MAX,0),Ok(Call::Exit(u64::MAX)));
        assert_eq!(Call::decode(4,u64::MAX,256),Ok(Call::Write{address:u64::MAX,len:256}));
        assert_eq!(Call::decode(4,0,257),Err(EINVAL));
        assert_eq!(Call::decode(4,0,u64::MAX),Err(EINVAL));
        assert_eq!(Call::decode(5,u64::MAX,0),Ok(Call::SleepUntil(u64::MAX)));
        assert_eq!(Call::decode(6,3,u64::MAX),Ok(Call::Send{grant:3,payload:u64::MAX}));
        assert_eq!(Call::decode(6,4,0),Err(EINVAL));
        assert_eq!(Call::decode(7,u64::MAX,0),Ok(Call::ReceiveUntil(u64::MAX)));
        assert_eq!(Call::decode(8,0x90000000,8),Ok(Call::Map{address:0x90000000,pages:8}));
        assert_eq!(Call::decode(9,0x90000000,1),Ok(Call::Unmap{address:0x90000000,pages:1}));
        for (addr,count) in [(1,1),(0,0),(0,9),(u64::MAX-4095,1)]{assert_eq!(Call::decode(8,addr,count),Err(EINVAL));}
        assert_eq!(Call::decode(10,0x90000000,2),Ok(Call::Protect{address:0x90000000,pages:2,writable:false}));
        assert_eq!(Call::decode(11,0x90000000,2),Ok(Call::Protect{address:0x90000000,pages:2,writable:true}));
        assert_eq!(Call::decode(11,1,1),Err(EINVAL));
        assert_eq!(Call::decode_args(12,1,0x80000000,256),Ok(Call::Read{descriptor:1,address:0x80000000,len:256}));
        assert_eq!(Call::decode_args(12,4,0,0),Err(EBADF));
        assert_eq!(Call::decode_args(12,0,0,u64::MAX),Err(EINVAL));
        assert_eq!(Call::decode(13,0,0),Ok(Call::Close(0)));
        assert_eq!(Call::decode(14,1,u64::MAX),Ok(Call::Seek{descriptor:1,offset:u64::MAX}));
        assert_eq!(Call::decode(u64::MAX,0,0),Err(ENOSYS));
    }
}
