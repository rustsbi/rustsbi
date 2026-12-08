//! Panic handler and fatal halt loop.

use runtime::hart::HartId;

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let hart_id = HartId::try_current()
        .map(|hart| hart.raw())
        .unwrap_or(usize::MAX);
    let fault = runtime::trap::FaultSnapshot::capture();
    error!("Hart {} {info}", hart_id);
    error!("-----------------------------");
    error!("mcause:  {:?}", fault.mcause);
    error!("mepc:    {:#018x}", fault.mepc.bits());
    error!("mtval:   {:#018x}", fault.mtval.bits());
    error!("-----------------------------");
    error!("Halting hart after RustSBI panic");
    halt_forever()
}

#[cold]
pub(crate) fn halt_forever() -> ! {
    loop {
        core::hint::spin_loop()
    }
}
