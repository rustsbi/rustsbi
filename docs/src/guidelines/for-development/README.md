# For Development

*Is it correct and efficient?*

This is the index of coding guidelines for firmware development and review.
Each guideline is anchored by a stable `short-name`
and listed with a one-line summary,
so a reader (or a review tool) can grasp the gist before opening the full text.

Runtime and Prototyper both run in M-mode and form a software authority boundary.
Runtime maintains machine-level safety invariants and owns the mechanisms and checks
required to maintain them. Prototyper implements SBI semantics and platform policy
through Runtime's restricted, typed interfaces. The code's responsibility follows
the guarantee it must uphold, including safe code that Runtime must trust to preserve
an invariant. These guidelines cover memory safety, hardware behavior, SBI semantics,
and startup handoff across that boundary.

## Index

**[SBI and Firmware Contracts](sbi-specific.md)**

- [`hsm-stop-lifecycle`](sbi-specific.md#hsm-stop-lifecycle): Stop harts without returning
- [`sbi-argument-order`](sbi-specific.md#sbi-argument-order): Map each SBI argument explicitly
- [`sbi-error-codes`](sbi-specific.md#sbi-error-codes): Return the specified errors
- [`shmem-disable-value`](sbi-specific.md#shmem-disable-value): Preserve the disable encoding
- [`atomic-csr-claim`](sbi-specific.md#atomic-csr-claim): Claim device interrupts atomically
- [`naked-call-abi`](sbi-specific.md#naked-call-abi): Preserve the naked call ABI
- [`translation-fence`](sbi-specific.md#translation-fence): Fence ADUE changes
- [`firmware-build-spec`](sbi-specific.md#firmware-build-spec): Reject incompatible firmware inputs
- [`run-firmware-tests`](sbi-specific.md#run-firmware-tests): Run kernels in test and bench commands
- [`measure-hot-paths`](sbi-specific.md#measure-hot-paths): Measure changes to hot paths

**[Memory Safety](memory-safety.md)**

- [`justify-unsafe-use`](memory-safety.md#justify-unsafe-use): Justify every use of `unsafe`
- [`document-safety-conds`](memory-safety.md#document-safety-conds): Document safety conditions
- [`module-boundary-safety`](memory-safety.md#module-boundary-safety): Reason about safety at the module boundary

**[Assembly Conventions](assembly-conventions.md)**

- [`asm-function-attributes`](assembly-conventions.md#asm-function-attributes): Place attributes directly before the function
- [`asm-prefer-balign`](assembly-conventions.md#asm-prefer-balign): Prefer `.balign` over `.align`
- [`trap-entry-abi-alignment`](assembly-conventions.md#trap-entry-abi-alignment): Keep the trap entry ABI aligned
- [`save-restore-csr-around-window`](assembly-conventions.md#save-restore-csr-around-window): Save and restore CSRs around an access window

**[CSR and Register Access](csr-access.md)**

- [`gate-arch-specific-accessors`](csr-access.md#gate-arch-specific-accessors): Gate architecture-specific accessors
- [`mask-writable-bits-only`](csr-access.md#mask-writable-bits-only): Mask exactly the spec-declared writable bits
- [`no-dead-hardware-setters`](csr-access.md#no-dead-hardware-setters): Do not generate setters hardware ignores
- [`expose-effects-as-operations`](csr-access.md#expose-effects-as-operations): Expose side effects as operations
- [`single-instruction-handshake`](csr-access.md#single-instruction-handshake): Complete device handshakes in a single instruction
- [`csr-access-contracts`](csr-access.md#csr-access-contracts): Separate hardware access requirements from Rust safety

**[Startup and Handoff](startup-handoff.md)**

- [`publish-before-release`](startup-handoff.md#publish-before-release): Publish shared state before releasing harts
