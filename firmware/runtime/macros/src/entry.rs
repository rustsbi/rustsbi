//! `#[entry]` expansion.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Expr, ItemFn, Token, parse::Parser};

struct EntryArgs {
    stack_size: Expr,
    hart_capacity: Expr,
    link_start: Expr,
    config: Expr,
    warm_boot: Expr,
}

fn parse_args(attribute: TokenStream) -> syn::Result<EntryArgs> {
    let mut stack_size = None;
    let mut hart_capacity = None;
    let mut link_start = None;
    let mut config = None;
    let mut warm_boot = None;

    let set_once = |slot: &mut Option<Expr>, name: &str, meta: syn::meta::ParseNestedMeta<'_>| {
        if slot.is_some() {
            return Err(meta.error(format!("duplicate `#[entry]` argument `{name}`")));
        }
        let _: Token![=] = meta.input.parse()?;
        *slot = Some(meta.input.parse()?);
        Ok(())
    };

    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("stack_size") {
            set_once(&mut stack_size, "stack_size", meta)
        } else if meta.path.is_ident("hart_capacity") {
            set_once(&mut hart_capacity, "hart_capacity", meta)
        } else if meta.path.is_ident("link_start") {
            set_once(&mut link_start, "link_start", meta)
        } else if meta.path.is_ident("config") {
            set_once(&mut config, "config", meta)
        } else if meta.path.is_ident("warm_boot") {
            set_once(&mut warm_boot, "warm_boot", meta)
        } else {
            Err(meta.error(
                "unsupported `#[entry]` argument; expected `stack_size`, `hart_capacity`, `link_start`, `config`, or `warm_boot`",
            ))
        }
    });
    parser.parse2(attribute)?;

    let missing = |name| {
        syn::Error::new(
            proc_macro2::Span::call_site(),
            format!("`#[entry]` requires `{name} = ...`"),
        )
    };
    Ok(EntryArgs {
        stack_size: stack_size.ok_or_else(|| missing("stack_size"))?,
        hart_capacity: hart_capacity.ok_or_else(|| missing("hart_capacity"))?,
        link_start: link_start.ok_or_else(|| missing("link_start"))?,
        config: config.ok_or_else(|| missing("config"))?,
        warm_boot: warm_boot.ok_or_else(|| missing("warm_boot"))?,
    })
}

pub(crate) fn expand(attribute: TokenStream, item: TokenStream) -> TokenStream {
    let args = match parse_args(attribute) {
        Ok(args) => args,
        Err(error) => return error.to_compile_error(),
    };
    let Ok(policy) = syn::parse2::<ItemFn>(item) else {
        return quote! { compile_error!("`entry` can be applied only to a function"); };
    };
    let policy_name = &policy.sig.ident;
    let stack_size = &args.stack_size;
    let hart_capacity = &args.hart_capacity;
    let link_start = &args.link_start;
    let config = &args.config;
    let warm_boot = &args.warm_boot;
    let start = include_str!("entry/start.S");
    let relocation = include_str!("entry/relocation.S");

    quote! {
        #policy

        const _: () = {
            #[used]
            #[unsafe(link_section = ".bss.stack")]
            static BOOT_STACK: ::runtime::__private::BootStack<{ #stack_size }> =
                ::runtime::__private::BootStack::uninit();

            // Keep contested startup signals on dedicated 64-byte cache lines so
            // spinning harts cannot invalidate LR/SC reservations on neighboring
            // `.bss` atomics on high-core-count SMP systems.
            #[expect(dead_code, reason = "field accessed via sym in start.S")]
            #[repr(C, align(64))]
            struct BootSignal(::core::sync::atomic::AtomicU32);

            static BOOT_LOCK: BootSignal = BootSignal(::core::sync::atomic::AtomicU32::new(0));
            static BOOT_READY: BootSignal = BootSignal(::core::sync::atomic::AtomicU32::new(0));
            const COLDBOOT_FN: fn(&::runtime::boot::BootInfo) -> ::runtime::boot::ColdbootHandoff =
                #policy_name;
            const WARMBOOT_FN: fn() -> ::runtime::hart::IsaExtensions = #warm_boot;
            const CONFIG_FN: fn() -> ::runtime::boot::BootConfig = #config;

            // Called only under BOOT_LOCK, before any hart enters coldboot or warmboot.
            extern "C" fn bootstrap(
                hart_id: usize,
                fdt_address: usize,
                dynamic_info_address: usize,
            ) -> usize {
                let capacity = #hart_capacity;
                let config = CONFIG_FN();
                // SAFETY: BOOT_LOCK serializes candidates on BOOT_STACK with tp zero.
                // The entry contract supplies stable boot records, secondary stacks
                // and an authorized target matching the platform's BootConfig.
                let elected = unsafe {
                    ::runtime::__private::bootstrap_boot_hart(
                        &BOOT_STACK,
                        capacity,
                        ::runtime::__private::BootArgs {
                            hart_id,
                            fdt_address,
                            dynamic_info_address,
                        },
                        config,
                    )
                }
                .expect("firmware entry rejected the platform description");
                usize::from(elected)
            }

            /// Runs Runtime's coldboot or warmboot flow and invokes the firmware entry callback.
            extern "C" fn entry_main(is_boot_hart: bool) -> ! {
                // SAFETY: Startup selected this hart's Runtime stack with
                // machine interrupts masked, MPRV clear, and mscratch zero.
                unsafe {
                    ::runtime::__private::boot_hart(is_boot_hart, COLDBOOT_FN, WARMBOOT_FN)
                }
            }

            /// Applies the linker's relative relocations before Rust memory is initialized.
            #[unsafe(naked)]
            unsafe extern "C" fn relocation_update() {
                ::core::arch::naked_asm!(
                    #relocation,
                    R_RISCV_RELATIVE = const R_RISCV_RELATIVE,
                    START_ADDRESS = const #link_start,
                    XLEN = const usize::BITS,
                )
            }

            const R_RISCV_RELATIVE: usize = 3;

            /// Enters firmware through the architectural boot protocol.
            #[unsafe(naked)]
            #[unsafe(link_section = ".text.entry")]
            #[unsafe(export_name = "_start")]
            unsafe extern "C" fn entry_start() -> ! {
                ::core::arch::naked_asm!(
                    #start,
                    early_vector = sym ::runtime::__private::halt_hart,
                    relocation_update = sym relocation_update,
                    locate_stack = sym ::runtime::__private::locate_stack,
                    boot_stack = sym BOOT_STACK,
                    stack_size = const #stack_size,
                    boot_lock = sym BOOT_LOCK,
                    boot_ready = sym BOOT_READY,
                    bootstrap = sym bootstrap,
                    main = sym entry_main,
                    XLEN = const usize::BITS,
                )
            }
        };
    }
}
