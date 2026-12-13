# Assembly Conventions

### Place attributes directly before the function (`asm-function-attributes`) {#asm-function-attributes}

Function attributes (`.global`, `.balign`, `.type`)
should be placed directly before the function label
and should not be indented.
Prefer `.global` over `.globl` for clarity.

```asm
.balign 4
.global foo
foo:
    li a0, 1
    ret
```

### Prefer `.balign` over `.align` (`asm-prefer-balign`) {#asm-prefer-balign}

The `.align` directive's behavior varies across architectures —
on some it specifies a byte count,
on others a power of two.
Use `.balign` for unambiguous byte-count alignment.

```rust
// Good — unambiguous
#[unsafe(naked)]
unsafe extern "C" fn _boot_header() -> ! {
    naked_asm!(
        "j _start",
        ".word 0",
        ".balign 8",
        ".dword 0x200000",
        ".dword iend - istart",
        ".dword {RISCV_HEAD_FLAGS}",
        ".word  {RISCV_HEADER_VERSION}",
        ".word  0",
        ".dword 0",
        ".dword {RISCV_IMAGE_MAGIC}",
        ".balign 4",
        ".word  {RISCV_IMAGE_MAGIC2}",
        ".word  0",
        RISCV_HEAD_FLAGS = const RISCV_HEAD_FLAGS,
        RISCV_HEADER_VERSION = const RISCV_HEADER_VERSION,
        RISCV_IMAGE_MAGIC = const RISCV_IMAGE_MAGIC,
        RISCV_IMAGE_MAGIC2 = const RISCV_IMAGE_MAGIC2,
    );
}
```

```asm
# Bad — architecture-dependent meaning
.align 12
```

### Keep the trap entry ABI aligned (`trap-entry-abi-alignment`) {#trap-entry-abi-alignment}

The trap entry path runs before any Rust prologue,
so it owns the ABI invariants itself:
the SP it hands to Rust code must be 16-byte aligned per the RISC-V psABI,
and the `mscratch` (or equivalent scratch register) handoff
must leave the register in the state the next trap entry expects.
State the invariant in a comment at the entry symbol
so a reviewer can check the arithmetic without simulating the whole path.

```asm
# Good — the alignment and the scratch contract are stated where they hold
trap_entry:
    csrrw sp, mscratch, sp   # swap in the trap stack; mscratch now holds sp
    addi sp, sp, -16         # keep sp 16-byte aligned for the C/Rust ABI
```

### Save and restore CSRs around an access window (`save-restore-csr-around-window`) {#save-restore-csr-around-window}

Code that temporarily changes a CSR to borrow a facility
(e.g. setting `mstatus.MPRV` to access guest memory,
reprogramming an indirect-select register like `miselect`)
must restore the original value on every exit path —
including error paths —
before any code that assumes the CSR's steady-state value can run.
Pair the restore with the set in the same function,
so the window is visible in one place.

Runtime's recoverable byte-access implementation in
[`firmware/runtime/src/trap/memory.rs`](https://github.com/rustsbi/rustsbi/blob/main/firmware/runtime/src/trap/memory.rs)
saves `mstatus` before enabling `MPRV` for one load or store.
The implementation uses dedicated assembly entry points and an `.ex_table`
record for each access window. The load entry receives `address` in `a0` and
`requested_status` in `a1`. The store entry receives `address`, `byte`, and
`requested_status` in `a0`, `a1`, and `a2`. Both return a status in `a0`.
Register `t0` holds the original `mstatus`, while `t1` is temporary scratch.

```rust,ignore
// Runtime's assembly entry points have this shape:
unsafe extern "C" {
    fn __rustsbi_mprv_load_u8(address: usize, requested_status: usize) -> isize;
    fn __rustsbi_mprv_store_u8(address: usize, byte: usize, requested_status: usize) -> isize;
}
```

The `csrrci t0, mstatus, 8` instruction atomically reads the original `mstatus`
into `t0` and clears `MIE`. The following instructions derive an access status
in `t1` from that saved value and the requested status. The load or store then
restores the saved `mstatus` on both paths. This excerpt is schematic and omits
the status-mask calculation and assembler options:

```asm
   csrrci t0, mstatus, 8    # save mstatus in t0 and clear MIE
   csrw mstatus, t1
1:
   lbu a0, 0(a0)
   csrw mstatus, t0
   ret
2:
   csrw mstatus, t0
   li a0, -1
   ret
   .pushsection .ex_table, "a", @progbits
   .long 1b - .
   .long 2b - .
   .popsection
```

The store entry uses the corresponding `sb` instruction and returns zero in
`a0` on success. Both entries return `-1` in `a0` after recovery. See the complete
[load and store definitions](https://github.com/rustsbi/rustsbi/blob/main/firmware/runtime/src/trap/memory.rs#L21-L65).

The Rust wrapper converts a negative return into the captured trap cause using
the private `capture_fault()` helper. The wrapper establishes the lower
privilege, MPRV, and interrupt invariants required by the assembly entry point.

The `.ex_table` entry maps the faulting load or store to a continuation that
restores the saved `mstatus` and returns a negative status. Runtime trap dispatch
looks up the faulting `mepc` in that table and resumes at the registered recovery
PC. Both successful access and fault recovery therefore restore `mstatus` before
the Rust wrapper resumes and returns a value or an `Error::Fault`.
