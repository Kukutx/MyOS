//! Version 1 of the small Heimdall reference user ABI (not Linux).
//! int 0x81; RAX number/result, RDI/RSI arguments. No native pointers in API.
pub const VERSION:u64=1;
pub const MAX_WRITE:usize=256;
pub const EFAULT:u64=(-14i64) as u64;
pub const EINVAL:u64=(-22i64) as u64;
pub const ENOSYS:u64=(-38i64) as u64;
pub const EIO:u64=(-5i64) as u64;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Call{Version,Yield,Exit(u64),Clock,Write{address:u64,len:usize},SleepUntil(u64)}
impl Call{
    pub fn decode(number:u64,first:u64,second:u64)->Result<Self,u64>{
        Ok(match number{
            0=>Self::Version,1=>Self::Yield,2=>Self::Exit(first),3=>Self::Clock,
            4=>{
                let len=usize::try_from(second).ok().filter(|n|*n<=MAX_WRITE).ok_or(EINVAL)?;
                Self::Write{address:first,len}
            }
            5=>Self::SleepUntil(first),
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
        assert_eq!(Call::decode(u64::MAX,0,0),Err(ENOSYS));
    }
}
