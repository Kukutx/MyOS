//! Bounded ATA PIO status waiting, independent of the I/O transport and timer.
use crate::DeviceError;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct WaitFault{pub status:u8,pub reason:DeviceError}
/// Sample status immediately, then after at most `intervals` waits.
/// The caller provides one bounded timer interval per wait, not an
/// uncalibrated spin loop. BSY masks ERR/DF/DRQ until it clears.
pub fn wait_status(mut read:impl FnMut()->u8,mut wait:impl FnMut(),data:bool,intervals:usize)->Result<(),WaitFault>{
    for i in 0..=intervals{
        let status=read();
        let failure=|reason|Err(WaitFault{status,reason});
        if status==0||status==0xff{return failure(DeviceError::NotReady);}
        if status&0x80==0{
            if status&0x21!=0{return failure(DeviceError::Io);}
            if (status&8!=0)==data{return Ok(());}
        }
        if i==intervals{return failure(DeviceError::NotReady);}
        wait();
    }
    unreachable!("inclusive wait always returns on its final sample")
}
#[cfg(test)]
mod tests{
    use super::*;
    use core::cell::Cell;
    #[test]fn busy_masks_stale_error_and_drq_and_waits_until_ready(){
        let samples=[0xd0,0xe9,0x50,0x58];
        let index=Cell::new(0);
        let result=wait_status(||samples[index.get()],||index.set(index.get()+1),true,3);
        assert_eq!(result,Ok(()));assert_eq!(index.get(),3);
    }
    #[test]fn exact_timeout_and_completion_require_only_bounded_waits(){
        let reads=Cell::new(0);let waits=Cell::new(0);
        let result=wait_status(||{reads.set(reads.get()+1);0xd0},||waits.set(waits.get()+1),true,500);
        assert_eq!(result,Err(WaitFault{status:0xd0,reason:DeviceError::NotReady}));
        assert_eq!((reads.get(),waits.get()),(501,500));
        assert_eq!(wait_status(||0x50,||panic!("already idle"),false,0),Ok(()));
        assert_eq!(wait_status(||0x58,||panic!("no allowance"),false,0),Err(WaitFault{status:0x58,reason:DeviceError::NotReady}));
    }
    #[test]fn missing_or_failed_device_never_waits_or_reports_success(){
        for (status,reason) in [(0,DeviceError::NotReady),(0xff,DeviceError::NotReady),(0x51,DeviceError::Io),(0x70,DeviceError::Io)]{
            for data in [true,false]{
                assert_eq!(wait_status(||status,||panic!("terminal status"),data,500),Err(WaitFault{status,reason}));
            }
        }
    }
}
