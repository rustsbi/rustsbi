//! Two-hart QEMU virt probe for RFENCE guest context and translation visibility.
//!
//! The payload and its page tables are in supervisor-owned RAM. No guest code
//! runs: the worker executes HLV from HS mode using only the fixture's mappings.

#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    arch::{asm, naked_asm},
    fmt::{self, Write},
    hint::spin_loop,
    sync::atomic::{self, AtomicBool, AtomicUsize, Ordering},
};

const HSM: usize = 0x48534d;
const RFENCE: usize = 0x52464e43;
const HART_START: usize = 0;
const HART_STOP: usize = 1;
const HART_GET_STATUS: usize = 2;
const STOPPED: usize = 1;
const GVMA_VMID: usize = 3;
const GVMA: usize = 4;
const VVMA_ASID: usize = 5;
const VVMA: usize = 6;
const NOT_SUPPORTED: isize = -2;
const INVALID_PARAM: isize = -3;

const PAGE_SIZE: usize = 4096;
const ENTRIES: usize = PAGE_SIZE / size_of::<usize>();
const VA: usize = 0x4000;
const GPA: usize = 0x4000_0000;
const MODE: usize = 8 << 60; // Sv39 / Sv39x4
const ID_SHIFT: usize = 44;
const VMID: usize = 1;
const ASID: usize = 1;
const LEAF: usize = 0xd3; // V/R/U/A/D; the guest performs only reads.
const VALUE_A: u32 = 0x1234;
const VALUE_B: u32 = 0x5678;

#[repr(C, align(4096))]
struct Table([AtomicUsize; ENTRIES]);

impl Table {
    const fn new() -> Self {
        Self([const { AtomicUsize::new(0) }; ENTRIES])
    }
}

#[repr(C, align(16384))]
struct GRoot([AtomicUsize; 4 * ENTRIES]);

#[repr(C, align(4096))]
struct DataPage(u32);

static G_ROOT: GRoot = GRoot([const { AtomicUsize::new(0) }; 4 * ENTRIES]);
static G_MID: Table = Table::new();
static G_LEAF: Table = Table::new();
static VS_ROOT: Table = Table::new();
static VS_MID: Table = Table::new();
static VS_LEAF: Table = Table::new();
static PAGE_A: DataPage = DataPage(VALUE_A);
static PAGE_B: DataPage = DataPage(VALUE_B);

const STACK_SIZE: usize = 16384;
#[repr(C, align(16))]
struct Stack {
    _bytes: [u8; STACK_SIZE],
}
static mut BOOT_STACK: Stack = Stack {
    _bytes: [0; STACK_SIZE],
};
static mut WORKER_STACK: Stack = Stack {
    _bytes: [0; STACK_SIZE],
};

static READY: AtomicBool = AtomicBool::new(false);
static COMMAND: AtomicUsize = AtomicUsize::new(0);
static OBSERVED: AtomicUsize = AtomicUsize::new(0);
static ROUND: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

#[repr(usize)]
enum Command {
    Check = 1,
    SelectBare,
    SelectCaller,
    Load,
    ExchangeFences,
    Stop,
}

/// # Safety
/// Prototyper must enter this QEMU payload exactly once, in S-mode with `satp`
/// Bare, before the worker starts. The linker provides a writable, 8-byte
/// aligned BSS range and a separate 16-byte aligned stack for each hart.
#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
unsafe extern "C" fn _start(_hart: usize, _dtb: usize) -> ! {
    naked_asm!(
        "lla t0, __bss_start",
        "lla t1, __bss_end",
        "2:",
        "bgeu t0, t1, 3f",
        "sd zero, 0(t0)",
        "addi t0, t0, 8",
        "j 2b",
        "3:",
        "lla sp, {stack} + {stack_size}",
        "csrci sstatus, 2",
        "csrw sie, zero",
        "lla t0, {trap}",
        "csrw stvec, t0",
        "tail {main}",
        stack = sym BOOT_STACK,
        stack_size = const STACK_SIZE,
        trap = sym trap,
        main = sym boot,
    );
}

/// # Safety
/// `hart_start` must enter this exactly once on the other hart, in HS-mode
/// with `satp` Bare, after the boot hart initializes the fixture's page tables.
#[unsafe(naked)]
unsafe extern "C" fn worker_entry(_hart: usize) -> ! {
    naked_asm!(
        "lla sp, {stack} + {stack_size}",
        "csrw sie, zero",
        "lla t0, {trap}",
        "csrw stvec, t0",
        "tail {main}",
        stack = sym WORKER_STACK,
        stack_size = const STACK_SIZE,
        trap = sym trap,
        main = sym worker,
    );
}

#[unsafe(link_section = ".text.trap")]
extern "C" fn trap() -> ! {
    let (cause, pc): (usize, usize);
    // SAFETY: The fixture installs this direct trap entry only after setting
    // its stack. Traps from the fixture do not return; CSR reads are in HS/S.
    unsafe { asm!("csrr {0}, scause", "csrr {1}, sepc", out(reg) cause, out(reg) pc) };
    panic!("unexpected supervisor trap: cause={cause:#x}, pc={pc:#x}");
}

fn sbi(eid: usize, fid: usize, args: [usize; 5]) -> (isize, usize) {
    let (error, value);
    // SAFETY: The payload runs in HS/S mode. The SBI ABI preserves registers
    // other than a0 and a1; these calls pass only scalars and the HSM entry PC.
    unsafe {
        asm!("ecall",
            in("a7") eid, in("a6") fid,
            inlateout("a0") args[0] => error, inlateout("a1") args[1] => value,
            in("a2") args[2], in("a3") args[3], in("a4") args[4],
        );
    }
    (error, value)
}

fn fence(fid: usize, target: usize, start: usize, size: usize, id: usize) -> isize {
    // Order this hart's PTE writes before asking another hart to fence.
    atomic::fence(Ordering::SeqCst);
    sbi(RFENCE, fid, [1, target, start, size, id]).0
}

fn ppn_field(address: usize) -> usize {
    (address >> 12) << 10
}

fn initialize_tables() {
    // VS table walks use the identity-mapped RAM leaf. The guest data GPA
    // takes a separate walk, so a test can change each translation stage alone.
    G_ROOT.0[2].store(ppn_field(0x8000_0000) | LEAF, Ordering::Relaxed);
    G_ROOT.0[GPA >> 30].store(ppn_field(&raw const G_MID as usize) | 1, Ordering::Relaxed);
    G_MID.0[0].store(ppn_field(&raw const G_LEAF as usize) | 1, Ordering::Relaxed);
    G_LEAF.0[1].store(
        ppn_field(&raw const PAGE_B as usize) | LEAF,
        Ordering::Relaxed,
    );
    VS_ROOT.0[0].store(ppn_field(&raw const VS_MID as usize) | 1, Ordering::Relaxed);
    VS_MID.0[0].store(
        ppn_field(&raw const VS_LEAF as usize) | 1,
        Ordering::Relaxed,
    );
    map_guest_data(GPA, &PAGE_A);
}

fn map_guest_data(gpa: usize, page: &'static DataPage) {
    VS_LEAF.0[VA / PAGE_SIZE].store(ppn_field(gpa) | LEAF, Ordering::Relaxed);
    G_LEAF.0[0].store(
        ppn_field(page as *const DataPage as usize) | LEAF,
        Ordering::Relaxed,
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Context {
    hgatp: usize,
    vsatp: usize,
}

impl Context {
    const BARE: Self = Self { hgatp: 0, vsatp: 0 };

    fn paged(vmid: usize, asid: usize) -> Self {
        Self {
            hgatp: MODE | (vmid << ID_SHIFT) | ((&raw const G_ROOT as usize) >> 12),
            vsatp: MODE | (asid << ID_SHIFT) | ((&raw const VS_ROOT as usize) >> 12),
        }
    }

    fn read() -> Self {
        let (hgatp, vsatp);
        // SAFETY: Only the H-enabled path and its HSM worker read these HS
        // CSRs. An unexpected illegal instruction terminates the fixture.
        unsafe { asm!("csrr {0}, hgatp", "csrr {1}, vsatp", out(reg) hgatp, out(reg) vsatp) };
        Self { hgatp, vsatp }
    }

    fn select(self) {
        // SAFETY: The H path alone reaches this on each hart, with local S
        // interrupts disabled and no running guest. The values select Bare
        // or fixture-owned tables. Clear VS-stage before changing G-stage and
        // order the new translation state before allowing any HLV.
        unsafe {
            asm!(
                ".option push", ".option arch, +h",
                "csrw vsatp, zero", "csrw hgatp, {hgatp}", "hfence.gvma x0, x0",
                "csrw vsatp, {vsatp}", "hfence.vvma x0, x0", ".option pop",
                hgatp = in(reg) self.hgatp, vsatp = in(reg) self.vsatp,
                options(nostack),
            );
        }
        assert_eq!(Self::read(), self, "fixture context was not installed");
    }
}

extern "C" fn worker(hart: usize) -> ! {
    let mut context = Context::paged(2, 2);
    context.select();
    // SAFETY: The worker is started only in HS mode on the homogeneous H VM.
    // Changing SPVP selects VU permissions only for the fixture's HLV loads.
    unsafe { asm!("csrc hstatus, {0}", in(reg) (1 << 8), options(nostack)) };
    READY.store(true, Ordering::Release);
    loop {
        let command = COMMAND.load(Ordering::Acquire);
        if command == 0 {
            spin_loop();
            continue;
        }
        assert_eq!(Context::read(), context, "RFENCE changed the target CSRs");
        match command {
            n if n == Command::Check as usize => {}
            n if n == Command::SelectBare as usize => {
                context = Context::BARE;
                context.select();
            }
            n if n == Command::SelectCaller as usize => {
                context = Context::paged(VMID, ASID);
                context.select();
            }
            n if n == Command::Load as usize => {
                assert_eq!(context, Context::paged(VMID, ASID));
                let value: usize;
                // SAFETY: The active VS/G mappings translate VA to one of
                // the initialized, aligned, readable VU data pages. A/D bits
                // are preset, and the boot hart waits before modifying PTEs.
                unsafe {
                    asm!(
                        ".option push", ".option arch, +h", "hlv.wu {0}, ({1})", ".option pop",
                        out(reg) value, in(reg) VA, options(nostack, readonly),
                    );
                }
                OBSERVED.store(value, Ordering::Relaxed);
            }
            n if n == Command::ExchangeFences as usize => exchange_fences(hart),
            n if n == Command::Stop as usize => {
                Context::BARE.select();
                panic!("hart_stop returned {:?}", sbi(HSM, HART_STOP, [0; 5]));
            }
            _ => unreachable!(),
        }
        COMMAND.store(0, Ordering::Release);
    }
}

fn command_worker(command: Command) -> usize {
    // One producer. Release publishes table changes before the worker reads;
    // the worker releases its result before clearing the command.
    COMMAND.store(command as usize, Ordering::Release);
    wait_worker();
    OBSERVED.load(Ordering::Relaxed)
}

fn wait_worker() {
    while COMMAND.load(Ordering::Acquire) != 0 {
        spin_loop();
    }
}

fn exchange_fences(hart: usize) {
    let peer = 1 - hart;
    for round in 1..=32 {
        ROUND[hart].store(round, Ordering::Release);
        while ROUND[peer].load(Ordering::Acquire) < round {
            spin_loop();
        }
        assert_eq!(fence(VVMA_ASID, peer, 0, 0, ASID), 0);
    }
}

fn check_restoration(target: usize) {
    for (fid, id) in [(VVMA, 0), (VVMA_ASID, ASID), (GVMA, 0), (GVMA_VMID, VMID)] {
        assert_eq!(fence(fid, target, 0, 0, id), 0, "RFENCE FID {fid}");
        command_worker(Command::Check);
        assert_eq!(Context::read(), Context::paged(VMID, ASID));
    }
}

fn check_visibility(target: usize) {
    // No target CSR writes between priming each translation and checking the
    // updated mapping, so the fixture itself does not invalidate the entry.
    for (vvma, gvma) in [(VVMA, GVMA), (VVMA_ASID, GVMA_VMID)] {
        map_guest_data(GPA, &PAGE_A);
        assert_eq!(fence(GVMA, target, 0, 0, 0), 0);
        assert_eq!(fence(VVMA, target, 0, 0, 0), 0);
        assert_eq!(command_worker(Command::Load), VALUE_A as usize);

        VS_LEAF.0[VA / PAGE_SIZE].store(ppn_field(GPA + PAGE_SIZE) | LEAF, Ordering::Relaxed);
        assert_eq!(fence(vvma, target, VA, PAGE_SIZE, ASID), 0);
        assert_eq!(
            command_worker(Command::Load),
            VALUE_B as usize,
            "VS-stage mapping"
        );

        VS_LEAF.0[VA / PAGE_SIZE].store(ppn_field(GPA) | LEAF, Ordering::Relaxed);
        assert_eq!(fence(VVMA, target, VA, PAGE_SIZE, 0), 0);
        assert_eq!(command_worker(Command::Load), VALUE_A as usize);
        G_LEAF.0[0].store(
            ppn_field(&raw const PAGE_B as usize) | LEAF,
            Ordering::Relaxed,
        );
        assert_eq!(fence(gvma, target, GPA, PAGE_SIZE, VMID), 0);
        assert_eq!(
            command_worker(Command::Load),
            VALUE_B as usize,
            "G-stage mapping"
        );
    }
}

extern "C" fn boot(hart: usize) -> ! {
    assert!(hart < 2, "the fixture requires QEMU virt -smp 2");
    match fence(GVMA, hart, 0, 0, 0) {
        NOT_SUPPORTED => {
            for fid in [GVMA, GVMA_VMID, VVMA, VVMA_ASID] {
                for mask in [0, 1] {
                    for start in [0, VA] {
                        assert_eq!(sbi(RFENCE, fid, [mask, hart, start, 0, 0]).0, NOT_SUPPORTED);
                    }
                }
            }
            writeln!(Console, "RFENCE guest (H=false): PASS").unwrap();
            finish(true);
        }
        0 => {}
        error => panic!("unexpected HFENCE return: {error}"),
    }

    initialize_tables();
    Context::paged(VMID, ASID).select();
    let target = 1 - hart;
    assert_eq!(
        sbi(HSM, HART_GET_STATUS, [target, 0, 0, 0, 0]),
        (0, STOPPED)
    );
    assert_eq!(
        sbi(
            HSM,
            HART_START,
            [target, worker_entry as *const () as usize, 0, 0, 0]
        )
        .0,
        0
    );
    while !READY.load(Ordering::Acquire) {
        spin_loop();
    }

    check_restoration(target);
    command_worker(Command::SelectBare);
    check_restoration(target);
    // VMID validation applies to a zero-length range and an empty target mask.
    for mask in [0, 1] {
        assert_eq!(
            sbi(RFENCE, GVMA_VMID, [mask, target, GPA, 0, 1 << 14]).0,
            INVALID_PARAM
        );
    }
    command_worker(Command::SelectCaller);
    check_visibility(target);
    COMMAND.store(Command::ExchangeFences as usize, Ordering::Release);
    exchange_fences(hart);
    wait_worker();

    COMMAND.store(Command::Stop as usize, Ordering::Release);
    while sbi(HSM, HART_GET_STATUS, [target, 0, 0, 0, 0]) != (0, STOPPED) {
        spin_loop();
    }
    Context::BARE.select();
    writeln!(Console, "RFENCE guest (H=true): PASS").unwrap();
    finish(true);
}

struct Console;

impl Write for Console {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        // SAFETY: Both byte addresses are QEMU virt UART registers mapped by
        // Prototyper for this Bare supervisor. They are not Rust memory.
        unsafe {
            for byte in text.bytes() {
                while (0x1000_0005 as *const u8).read_volatile() & 0x20 == 0 {}
                (0x1000_0000 as *mut u8).write_volatile(byte);
            }
        }
        Ok(())
    }
}

fn finish(passed: bool) -> ! {
    // SAFETY: This aligned word is the QEMU virt test finisher MMIO, not Rust
    // memory. Only the boot hart reports success after the worker has stopped.
    unsafe { (0x10_0000 as *mut u32).write_volatile(if passed { 0x5555 } else { 0x1_3333 }) };
    loop {
        spin_loop();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    let _ = writeln!(Console, "RFENCE guest: FAIL: {info}");
    finish(false);
}
