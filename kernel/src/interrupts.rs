//! Single-core x86_64 legacy PIC/PIT platform adapter.
//! User faults return to the dispatcher; unhandled kernel faults fail closed.
use core::{arch::asm, sync::atomic::{AtomicU64, Ordering}};
use heimdall_hal::Clock;
const DIVISOR:u16=11932;
const PIT_HZ:u64=1193182;
#[no_mangle]
static TIMER_TICKS: AtomicU64 = AtomicU64::new(0);

#[repr(C,packed)]
#[derive(Clone,Copy)]
struct Gate { low:u16, selector:u16, ist:u8, attributes:u8, middle:u16, high:u32, reserved:u32 }
impl Gate {
    const EMPTY:Self=Self{low:0,selector:0,ist:0,attributes:0,middle:0,high:0,reserved:0};
    fn interrupt(address:usize)->Self {Self::with_dpl(address,0)}
    fn with_dpl(address:usize,dpl:u8)->Self {
        Self{low:address as u16,selector:8,ist:0,attributes:0x8e|(dpl<<5),middle:(address>>16) as u16,high:(address>>32) as u32,reserved:0}
    }
}
#[repr(C,packed)]
struct Idtr { limit:u16, base:u64 }
static mut IDT:[Gate;256]=[Gate::EMPTY;256];
extern "C" {
    fn heimdall_timer_isr(); fn heimdall_fatal_isr();
    fn heimdall_user_exit_isr();fn heimdall_user_call_isr();fn heimdall_user_pf_isr();fn heimdall_user_gp_isr();
    fn heimdall_user_de_isr();fn heimdall_user_ud_isr();fn heimdall_user_nm_isr();
    fn heimdall_user_mf_isr();fn heimdall_user_xm_isr();
    fn heimdall_user_db_isr();fn heimdall_user_bp_isr();fn heimdall_user_of_isr();fn heimdall_user_br_isr();
    fn heimdall_user_ts_isr();fn heimdall_user_np_isr();fn heimdall_user_ss_isr();
    fn heimdall_user_ac_isr();fn heimdall_user_cp_isr();
}
/// SAFETY: bootstrap CPU, initialized IDT, interrupts disabled, valid TSS.
pub unsafe fn enable_user_gates(){
    let table=core::ptr::addr_of_mut!(IDT).cast::<Gate>();
    unsafe{
        table.add(0x80).write(Gate::with_dpl(heimdall_user_exit_isr as *const () as usize,3));
        table.add(0x81).write(Gate::with_dpl(heimdall_user_call_isr as *const () as usize,3));
        table.add(14).write(Gate::interrupt(heimdall_user_pf_isr as *const () as usize));
        table.add(13).write(Gate::interrupt(heimdall_user_gp_isr as *const () as usize));
        table.add(0).write(Gate::interrupt(heimdall_user_de_isr as *const () as usize));
        table.add(6).write(Gate::interrupt(heimdall_user_ud_isr as *const () as usize));
        table.add(7).write(Gate::interrupt(heimdall_user_nm_isr as *const () as usize));
        table.add(16).write(Gate::interrupt(heimdall_user_mf_isr as *const () as usize));
        table.add(19).write(Gate::interrupt(heimdall_user_xm_isr as *const () as usize));
        table.add(1).write(Gate::interrupt(heimdall_user_db_isr as *const () as usize));
        table.add(3).write(Gate::with_dpl(heimdall_user_bp_isr as *const () as usize,3));
        table.add(4).write(Gate::with_dpl(heimdall_user_of_isr as *const () as usize,3));
        table.add(5).write(Gate::interrupt(heimdall_user_br_isr as *const () as usize));
        table.add(10).write(Gate::interrupt(heimdall_user_ts_isr as *const () as usize));
        table.add(11).write(Gate::interrupt(heimdall_user_np_isr as *const () as usize));
        table.add(12).write(Gate::interrupt(heimdall_user_ss_isr as *const () as usize));
        table.add(17).write(Gate::interrupt(heimdall_user_ac_isr as *const () as usize));
        table.add(21).write(Gate::interrupt(heimdall_user_cp_isr as *const () as usize));
    }
}
unsafe fn out(port:u16,value:u8) {
    // SAFETY: caller owns privileged legacy platform I/O.
    unsafe { asm!("out dx, al",in("dx")port,in("al")value,options(nomem,nostack,preserves_flags)); }
}
unsafe fn pic_write(port:u16,value:u8) {
    unsafe { out(port,value); out(0x80,0); }
}
/// Must run exactly once on the bootstrap CPU with interrupts disabled.
/// The caller keeps all other IRQs masked until handlers are installed.
pub unsafe fn initialize() {
    let table=core::ptr::addr_of_mut!(IDT).cast::<Gate>();
    let fatal=Gate::interrupt(heimdall_fatal_isr as *const () as usize);
    let timer=Gate::interrupt(heimdall_timer_isr as *const () as usize);
    unsafe {
        for i in 0..256 { table.add(i).write(if i==32 {timer}else{fatal}); }
        let idtr=Idtr{limit:(core::mem::size_of::<[Gate;256]>()-1) as u16,base:table as u64};
        asm!("lidt [{}]",in(reg)&idtr,options(readonly,nostack,preserves_flags));
        pic_write(0x21,0xff);pic_write(0xa1,0xff);
        pic_write(0x20,0x11);pic_write(0xa0,0x11);
        pic_write(0x21,0x20);pic_write(0xa1,0x28);
        pic_write(0x21,4);pic_write(0xa1,2);
        pic_write(0x21,1);pic_write(0xa1,1);
        pic_write(0x21,0xff);pic_write(0xa1,0xff);
        out(0x43,0x34);out(0x40,DIVISOR as u8);out(0x40,(DIVISOR>>8) as u8);
        pic_write(0x21,0xfe);
    }
}
pub struct PitClock;
impl PitClock {
    pub fn ticks(&self)->u64 { TIMER_TICKS.load(Ordering::Relaxed) }
    /// Wait with interrupts enabled only during the halt. Caller owns boot CPU.
    pub unsafe fn wait_tick(&self) {
        unsafe {asm!("sti","hlt","cli",options(nostack));}
    }
}
impl Clock for PitClock {
    fn now_ns(&self)->u64 {
        let ns=(self.ticks() as u128)*(DIVISOR as u128)*1_000_000_000/(PIT_HZ as u128);
        ns.min(u64::MAX as u128) as u64
    }
}
