//! Single-CPU ring-3 entry and a bounded return/fault boundary.
use core::{arch::asm,ptr::{addr_of_mut,read_volatile,write_volatile,write_unaligned}};
#[repr(C,align(16))]
struct Stack([u8;16384]);
#[repr(C,align(16))]
struct Tss([u8;104]);
#[repr(C,packed)]
struct Gdtr{limit:u16,base:u64}
static mut STACK:Stack=Stack([0;16384]);
static mut TSS:Tss=Tss([0;104]);
static mut GDT:[u64;7]=[0;7];
extern "C"{
    fn heimdall_enter_user(rip:u64,rsp:u64,flags:u64)->u64;
    static mut USER_VALUE:u64;
    static mut USER_ERROR:u64;
}
#[derive(Debug,PartialEq,Eq)]
pub struct Exit{pub kind:u64,pub value:u64,pub error:u64}
/// SAFETY: once on the bootstrap CPU with interrupts disabled, after IDT setup.
pub unsafe fn initialize(){
    let tss=addr_of_mut!(TSS).cast::<u8>();
    let stack=addr_of_mut!(STACK).cast::<u8>();
    let gdt=addr_of_mut!(GDT).cast::<u64>();
    unsafe{
        write_unaligned(tss.add(4).cast::<u64>(),stack.add(16384) as u64);
        // No I/O permission bitmap: all ring-3 port I/O is forbidden.
        write_unaligned(tss.add(102).cast::<u16>(),104);
        let base=tss as u64;
        let low=103|((base&0x00ff_ffff)<<16)|(0x89u64<<40)|((base&0xff00_0000)<<32);
        for (i,value) in [0,0x00af9a000000ffff,0x00cf92000000ffff,
            0x00cff2000000ffff,0x00affa000000ffff,low,base>>32].into_iter().enumerate(){
            write_volatile(gdt.add(i),value);
        }
        let gdtr=Gdtr{limit:55,base:gdt as u64};
        asm!("lgdt [{}]",in(reg)&gdtr,options(readonly,nostack,preserves_flags));
        asm!("ltr ax",in("ax")0x28u16,options(nostack,preserves_flags));
        crate::interrupts::enable_user_gates();
    }
}
/// SAFETY: current root has only the intended user pages, valid user RIP
/// and stack, initialized TSS/IDT, interrupts disabled, no nested invocation.
/// The caller supplies code that cannot escape the reference execution model.
pub unsafe fn run(rip:u64,rsp:u64,timer:bool)->Exit{
    unsafe{
        write_volatile(addr_of_mut!(USER_VALUE),0);
        write_volatile(addr_of_mut!(USER_ERROR),0);
        let kind=heimdall_enter_user(rip,rsp,2|if timer{0x200}else{0});
        Exit{kind,value:read_volatile(addr_of_mut!(USER_VALUE)),error:read_volatile(addr_of_mut!(USER_ERROR))}
    }
}
