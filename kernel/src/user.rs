//! Single-CPU ring-3 entry and a bounded return/fault boundary.
use core::{arch::asm,ptr::{addr_of_mut,read_volatile,write_volatile,write_unaligned}};
#[repr(C,align(4096))]
struct Stack{guard:[u8;4096],bytes:[u8;16384]}
#[repr(C,align(16))]
struct Tss([u8;104]);
#[repr(C,packed)]
struct Gdtr{limit:u16,base:u64}
static mut STACK:Stack=Stack{guard:[0;4096],bytes:[0;16384]};
pub fn guard_page()->u64{unsafe{core::ptr::addr_of_mut!((*addr_of_mut!(STACK)).guard) as u64}}
static mut TSS:Tss=Tss([0;104]);
static mut GDT:[u64;7]=[0;7];
extern "C"{
    fn heimdall_enter_user(context:*mut Context)->u64;
    static mut USER_VALUE:u64;
    static mut USER_ERROR:u64;
}
#[derive(Debug,PartialEq,Eq)]
pub struct Exit{pub kind:u64,pub value:u64,pub error:u64}
/// SAFETY: once on the bootstrap CPU with interrupts disabled, after IDT setup.
pub unsafe fn initialize(){
    let tss=addr_of_mut!(TSS).cast::<u8>();
    let stack=unsafe{core::ptr::addr_of_mut!((*addr_of_mut!(STACK)).bytes).cast::<u8>()};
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
/// Assembly ABI: r15..r8, rbp,rdi,rsi,rdx,rcx,rbx,rax, then iret frame.
#[repr(C)]
pub struct Context{
    pub(crate) regs:[u64;15],
    pub(crate) rip:u64,
    cs:u64,flags:u64,rsp:u64,ss:u64,
}
const _:()=assert!(core::mem::size_of::<Context>()==160);
const _:()=assert!(core::mem::offset_of!(Context,rip)==120);
const _:()=assert!(core::mem::offset_of!(Context,rsp)==144);
impl Context{
    pub fn new(rip:u64,rsp:u64)->Self{
        Self{regs:[0;15],rip,cs:0x23,flags:2,rsp,ss:0x1b}
    }
    /// SAFETY: current root maps the intended user pages, context belongs to
    /// this root, initialized TSS/IDT, interrupts disabled, no nesting.
    /// Only integer user state is supported; FPU/SIMD access faults.
    pub unsafe fn resume(&mut self,timer:bool)->Exit{
        // Reassert privilege selectors and sanitize return flags. Preserve
        // arithmetic and direction flags, not debug or I/O privilege bits.
        self.cs=0x23;self.ss=0x1b;
        self.flags=(self.flags&0xcd5)|2|if timer{0x200}else{0};
        unsafe{
            write_volatile(addr_of_mut!(USER_VALUE),0);
            write_volatile(addr_of_mut!(USER_ERROR),0);
            let cr0:u64;
            asm!("mov {}, cr0",out(reg)cr0,options(nostack,preserves_flags));
            // Trap unsupported x87/SIMD state rather than share registers
            // across user tasks. Kernel/handler code here is integer-only.
            asm!("mov cr0, {}",in(reg)(cr0|8),options(nostack,preserves_flags));
            let kind=heimdall_enter_user(self);
            asm!("mov cr0, {}",in(reg)cr0,options(nostack,preserves_flags));
            Exit{kind,value:read_volatile(addr_of_mut!(USER_VALUE)),error:read_volatile(addr_of_mut!(USER_ERROR))}
        }
    }
}
/// SAFETY: same as Context::resume; only fixed test programs are supported.
pub unsafe fn run(rip:u64,rsp:u64,timer:bool)->Exit{
    unsafe{Context::new(rip,rsp).resume(timer)}
}
