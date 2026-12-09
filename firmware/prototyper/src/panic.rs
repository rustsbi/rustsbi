//! Panic handler emitting fault diagnostics directly to the console before halting.

use runtime::{hart::HartId, irq, trap::FaultSnapshot};

use crate::console;

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let _irq = irq::disable_local();
    let hart_id = HartId::try_current().map(HartId::raw).unwrap_or(usize::MAX);
    let fault = FaultSnapshot::capture();
    console::try_write_line(format_args!("[RustSBI] PANIC - Hart {hart_id} {info}"));
    console::try_write_line(format_args!("-----------------------------"));
    console::try_write_line(format_args!("mcause:  {:?}", fault.mcause));
    console::try_write_line(format_args!("mepc:    {:#018x}", fault.mepc.bits()));
    console::try_write_line(format_args!("mtval:   {:#018x}", fault.mtval.bits()));
    console::try_write_line(format_args!("-----------------------------"));
    console::try_write_line(format_args!("Halting hart after RustSBI panic"));
    irq::disable_local_and_halt()
}
