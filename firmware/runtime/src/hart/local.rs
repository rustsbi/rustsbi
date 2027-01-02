//! Statically declared per-hart storage backed by `.hart_local` and cached in `tp`.
//!
//! The linker collects one initializer per variable. Each hart gets a
//! 128-byte-aligned clone addressed through `tp` (`x4`).

use alloc::alloc::{Layout, alloc, handle_alloc_error};
use core::sync::atomic::{AtomicUsize, Ordering};

use super::HartId;
use crate::irq::DisabledLocalIrqGuard;

/// Per-hart clone alignment and stride granularity (isolates cache lines across harts).
pub(crate) const HART_LOCAL_ALIGN: usize = 128;

pub(crate) type Initializer = unsafe fn(*mut u8);

static BASE: AtomicUsize = AtomicUsize::new(0);
static STRIDE: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" {
    static __hart_local_start: u8;
    static __hart_local_end: u8;
    static __hart_local_init_start: u8;
    static __hart_local_init_end: u8;
}

/// Reads the current hart's `.hart_local` base from `tp` (`0` before `locate_stack`).
#[inline(always)]
fn current_base() -> usize {
    let base: usize;
    // SAFETY: Reading `tp` (`x4`) has no side effects; Runtime owns `tp` in M-mode.
    unsafe {
        core::arch::asm!(
            "mv {base}, tp",
            base = out(reg) base,
            options(nomem, nostack, preserves_flags),
        );
    }
    base
}

/// Returns whether `tp` has been initialized with this hart's `.hart_local` base.
#[inline(always)]
pub(crate) fn is_ready() -> bool {
    current_base() != 0
}

/// Allocates and initializes one `.hart_local` clone per enabled hart,
/// returning `(base, stride)`.
pub(super) fn init(hart_count: usize) -> (*mut u8, usize) {
    assert!(hart_count > 0, "hart_local requires at least one hart");
    assert_eq!(
        BASE.load(Ordering::Relaxed),
        0,
        "hart_local storage already initialized"
    );

    let start = &raw const __hart_local_start as usize;
    let end = &raw const __hart_local_end as usize;
    let template_len = end.checked_sub(start).expect("invalid .hart_local bounds");
    assert!(template_len > 0, ".hart_local section must not be empty");
    assert!(
        start.is_multiple_of(HART_LOCAL_ALIGN),
        "__hart_local_start must be 128-byte aligned"
    );

    let stride = template_len
        .checked_next_multiple_of(HART_LOCAL_ALIGN)
        .expect(".hart_local stride overflow");
    let total = hart_count
        .checked_mul(stride)
        .expect(".hart_local total size overflow");
    let layout =
        Layout::from_size_align(total, HART_LOCAL_ALIGN).expect("valid .hart_local layout");

    // SAFETY: `total > 0` because `hart_count > 0` and `stride >= HART_LOCAL_ALIGN`.
    let base = unsafe { alloc(layout) };
    if base.is_null() {
        handle_alloc_error(layout);
    }

    let init_start = &raw const __hart_local_init_start as usize;
    let init_end = &raw const __hart_local_init_end as usize;
    for addr in (init_start..init_end).step_by(size_of::<Initializer>()) {
        let initialize: Initializer;
        // SAFETY: Each entry is a separately allocated, relocated function
        // pointer. Its initializer owns one slot in each unpublished clone.
        unsafe {
            core::arch::asm!(
                ".if {xlen} == 64",
                "ld {init}, 0({addr})",
                ".else",
                "lw {init}, 0({addr})",
                ".endif",
                xlen = const usize::BITS,
                addr = in(reg) addr,
                init = out(reg) initialize,
                options(readonly, nostack, preserves_flags),
            );
            for index in 0..hart_count {
                initialize(base.add(index * stride));
            }
        }
    }

    STRIDE.store(stride, Ordering::Relaxed);
    BASE.store(base as usize, Ordering::Release);
    (base, stride)
}

/// A per-hart static variable instantiated once per enabled hart in `.hart_local`.
#[repr(transparent)]
pub(crate) struct HartLocal<T: Send + 'static>(T);

// SAFETY: Each clone is initialized during single-hart
// coldboot `init` before any access. Cross-hart reads (`get`/`current`) require
// `T: Sync`, while `get_with` borrows only the current hart's clone with
// local interrupts disabled (`&DisabledLocalIrqGuard`).
unsafe impl<T: Send + 'static> Sync for HartLocal<T> {}

impl<T: Send + 'static> HartLocal<T> {
    /// Creates a `.hart_local` template entry.
    ///
    /// # Safety
    ///
    /// The caller must place this value in a `static` annotated with
    /// `#[unsafe(link_section = ".hart_local")]`.
    pub(crate) const unsafe fn __new_static(value: T) -> Self {
        const {
            assert!(
                align_of::<T>() <= HART_LOCAL_ALIGN,
                "hart_local! type alignment exceeds 128 bytes"
            );
            assert!(
                !core::mem::needs_drop::<T>(),
                "hart_local! values live for 'static and must not require Drop"
            );
        }
        Self(value)
    }

    #[inline(always)]
    fn offset(&self) -> usize {
        let start = &raw const __hart_local_start as usize;
        let end = &raw const __hart_local_end as usize;
        let addr = core::ptr::from_ref(self) as usize;
        debug_assert!(
            addr >= start && addr + size_of::<T>() <= end,
            "HartLocal static must reside inside .hart_local"
        );
        addr - start
    }

    #[inline(always)]
    fn ptr_for_base(&self, base: usize) -> *const T {
        let slot = base + self.offset();
        debug_assert!(slot.is_multiple_of(align_of::<T>()));
        slot as *const T
    }

    /// Initializes the clone at `clone_base` during single-hart topology publication.
    ///
    /// # Safety
    ///
    /// The caller must own the unpublished clone at `clone_base`.
    pub(crate) unsafe fn init_clone(&self, clone_base: *mut u8, value: T) {
        // SAFETY: The clone has the section's alignment and covers this slot.
        unsafe { clone_base.add(self.offset()).cast::<T>().write(value) };
    }

    /// Borrows this variable's instance for `hart`.
    #[inline]
    pub(crate) fn get(&self, hart: HartId) -> &'static T
    where
        T: Sync,
    {
        let base = BASE.load(Ordering::Acquire);
        debug_assert_ne!(base, 0, "hart_local used before topology publication");
        let stride = STRIDE.load(Ordering::Relaxed);
        // SAFETY: Holding `HartId` guarantees `hart.index() < hart_count` and
        // `base + index * stride + offset` points to an initialized `'static` clone.
        unsafe { &*self.ptr_for_base(base + hart.index() * stride) }
    }

    /// Borrows this variable's instance for the current hart in O(1) via `tp`.
    #[inline]
    pub(crate) fn current(&self) -> &'static T
    where
        T: Sync,
    {
        let base = current_base();
        debug_assert_ne!(
            base, 0,
            "hart_local::current called before tp initialization"
        );
        // SAFETY: `tp` holds this hart's initialized `'static` `.hart_local` base.
        unsafe { &*self.ptr_for_base(base) }
    }

    /// Borrows this variable's instance for the current hart while local
    /// machine interrupts are disabled.
    #[inline]
    pub(crate) fn get_with<'a>(&self, _irq: &'a DisabledLocalIrqGuard) -> &'a T {
        let base = current_base();
        debug_assert_ne!(
            base, 0,
            "hart_local::get_with called before tp initialization"
        );
        // SAFETY: `tp` holds this hart's clone and `_irq` masks local interrupts for `'a`.
        unsafe { &*self.ptr_for_base(base) }
    }

    /// Borrows the current hart's clone assuming `tp` is initialized and local IRQs are masked.
    ///
    /// # Safety
    ///
    /// `is_ready()` must be true and `mstatus.MIE` must be clear for the borrow's lifetime.
    #[inline(always)]
    pub(crate) unsafe fn current_unchecked(&self) -> &T {
        let base = current_base();
        debug_assert_ne!(base, 0);
        // SAFETY: Caller guarantees initialized `tp` and local IRQ exclusion.
        unsafe { &*self.ptr_for_base(base) }
    }
}

/// Declares statically initialized per-hart variables in the `.hart_local` section.
macro_rules! hart_local {
    ($( $(#[$attr:meta])* $vis:vis static $name:ident: $t:ty = $init:expr; )*) => {
        $(
            #[unsafe(link_section = ".hart_local")]
            $(#[$attr])*
            $vis static $name: $crate::hart::local::HartLocal<$t> = {
                #[used]
                #[unsafe(link_section = ".hart_local.init")]
                static __INIT: $crate::hart::local::Initializer = |clone_base| {
                    // SAFETY: Coldboot passes an exclusive, unpublished clone.
                    unsafe { $name.init_clone(clone_base, const { $init }) }
                };

                let value: $t = $init;
                // SAFETY: Placed in `.hart_local` and replicated per hart before use.
                unsafe { $crate::hart::local::HartLocal::__new_static(value) }
            };
        )*
    };
}

pub(crate) use hart_local;
