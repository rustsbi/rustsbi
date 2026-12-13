# Rust Conventions

### Create crates with kebab-case names (`kebab-case-crate-names`) {#kebab-case-crate-names}

RustSBI workspace package names use lowercase kebab-case. Follow that convention
when adding a crate so package names remain consistent across the workspace.

```toml
# Good
[package]
name = "rustsbi-csr"
description = "RISC-V CSR instructions and hardware access layer for RustSBI runtime"
version = "0.0.0"
```

```toml
# Inconsistent with the workspace package-name convention
[package]
name = "short_vis_path"
```

### Follow Rust CamelCase and acronym capitalization (`camel-case-acronyms`) {#camel-case-acronyms}

Type names follow Rust's CamelCase convention.
Acronyms are title-cased per the Rust API Guidelines:

```rust
// Good
SbiRet
IpiRequest
PmpConfig
HartId
Uart16550

// Less idiomatic acronym capitalization
SBIRet
IPIRequest
MMIORegion
UART16550
```

### Name callable values clearly (`callable-names`) {#callable-names}

Choose a closure or function-pointer name that makes its role clear in context.
The `_fn` suffix can help when a callable is stored alongside values with similar
names. RustSBI also uses callable names without the suffix when their use is clear.

```rust,no_run
use crate::{error::Error, timer};

let read_time = || timer::now()?.map(|value| value as u32).ok_or(Error::Failed);
let start = read_time()?;
```

This pattern appears in
[`a27l2.rs`](https://github.com/rustsbi/rustsbi/blob/main/firmware/prototyper/src/board/allwinner_v821/a27l2.rs#L172-L177).

### Use `#[expect(dead_code)]` with restraint (`expect-dead-code`) {#expect-dead-code}

In general, dead code should be avoided because
_(i)_ it introduces unnecessary maintenance overhead, and
_(ii)_ its correctness can only be guaranteed
by manual and error-prone review.

Dead code is acceptable only when all of these hold:

1. A _concrete case_ will be implemented in the future
   that turns the dead code into used code.
2. The semantics are _clear_ enough,
   even without the use case.
3. The dead code is _simple_ enough
   that both the committer and the reviewer
   can be confident it is correct without testing.
4. It serves as a counterpart to existing non-dead code.

For example, it is fine to add ABI constants
that are unused because the corresponding feature
is partially implemented.

### Preserve attribute-macro order (`preserve-attr-order`) {#preserve-attr-order}

Procedural attribute macros can transform an item,
and derive macros can consume helper attributes.
Keep attributes in the order required by their documented contracts
and by the surrounding RustSBI code.
Do not alphabetize attributes when reordering could change macro behavior.
The order of traits inside `#[derive(...)]` is a formatting choice
unless a macro documents an order requirement.

```rust
// Keep the order used by this RustSBI attribute and derive pipeline.
#[runtime::sbi_policy]
#[derive(RustSBI)]
#[rustsbi(dynamic, crate = rustsbi)]
struct SbiDispatcher {}
```

This order follows the RustSBI policy and derive setup in
[`firmware/prototyper/src/sbi/mod.rs`](https://github.com/rustsbi/rustsbi/blob/main/firmware/prototyper/src/sbi/mod.rs#L47-L50).

### Suppress lints at the narrowest scope (`narrow-lint-suppression`) {#narrow-lint-suppression}

When suppressing lints,
the suppression should affect as little scope as possible.
This makes readers aware
of the exact places where the lint is generated
and makes it easier for subsequent committers
to maintain the suppression.

```rust,ignore
// Good — only the single function that triggers the lint is marked, with a reason
#[expect(
    clippy::result_large_err,
    reason = "fixed-size reports preserve all failures without requiring a heap allocator"
)]
pub(super) fn test() -> TestResult {
    // ...
}

// Bad — the entire trait is suppressed
#[expect(dead_code)]
trait SomeTrait { ... }
```

There is one exception:
if it is clear enough
that every member will trigger the lint,
it is reasonable to expect the lint at the type level.

```rust,ignore
#[expect(non_camel_case_types)]
enum SomeEnum {
    FOO_ABC,
    BAR_DEF,
}
```

### Follow RFC 1574 summary line conventions (`rfc1574-summary`) {#rfc1574-summary}

The first line of a doc comment should be concise and one sentence.
Its grammatical form depends on what the item is:

- **Functions and methods** — third-person singular present indicative verb
  ("Returns", "Creates", "Acquires"), describing the action performed.
- **Types (structs, enums, traits, type aliases), modules, and fields** —
  a noun phrase naming the thing, not describing an action.
  This matches the Rust standard library convention
  (e.g., `Vec` is "A contiguous growable array type").

```rust,ignore
/// Returns the underlying interrupt identity number as `u16`.
#[inline]
pub const fn number(self) -> u16 {
    self.number.get()
}

/// Iterator over the hart IDs selected by a [`HartMask`].
///
/// Iterates from the lowest selected ID to the highest.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct HartIds {
    inner: UnvisitedMask,
}
```

This excerpt follows
[`HartIds`](https://github.com/rustsbi/rustsbi/blob/main/library/sbi-spec/src/binary/hart_mask.rs#L165-L172).

### Document behavior and contract conditions (`document-contracts`) {#document-contracts}

Doc comments should describe observable behavior,
usage conditions, errors, and any hardware or synchronization effects
that callers must account for.
Omit internal choices that can change without affecting that contract.

```rust
// Good — documents behavior the caller relies on
/// Claims the top pending interrupt from this IMSIC interrupt file.
///
/// Returns the claimed interrupt identity. The caller must own claims for this
/// interrupt file. The claim and returned identity come from a single CSR
/// instruction.

// Bad — exposes a private representation with no contract value
/// Returns the length of the internal `HashMap`
/// that tracks connections by socket address.
```
