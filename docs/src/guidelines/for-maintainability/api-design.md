# API Design and Visibility

### Use types to enforce invariants (`rust-type-invariants`) {#rust-type-invariants}

Leverage the type system
to make illegal states _unrepresentable_.

Define newtypes to encode domain constraints.

```rust
// Good — construction preserves the architectural range 1..=2047
use core::num::NonZeroU16;

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Iid(NonZeroU16);

impl Iid {
    const MAX_NUMBER: u16 = 0x7ff;

    pub const fn new(number: u16) -> Option<Self> {
        if number > Self::MAX_NUMBER {
            return None;
        }
        match NonZeroU16::new(number) {
            Some(number) => Some(Self(number)),
            None => None,
        }
    }
}

// Bad — `u16` admits invalid values for interrupt identities
pub type Iid = u16;
```

Prefer enums over bare integers and boolean flags.

```rust,ignore
// Integer input can admit unsupported or ambiguous reset kinds.
fn system_reset(reset_type: u32) { /* ... */ }
```

Use generic parameters to carry type-level intent where that is useful.

The `Physical<P>` type in
[`library/sbi-spec/src/binary/physical_slice.rs`](https://github.com/rustsbi/rustsbi/blob/main/library/sbi-spec/src/binary/physical_slice.rs)
uses `P` as a type-level hint for intended access. Its constructor accepts an
address and length without validating the physical range, mapping, permissions,
or exclusivity of access.

```rust,ignore
// Excerpt of the type's representation. `P` records intent, not a proof.
use core::marker::PhantomData;

#[derive(Clone, Copy)]
pub struct Physical<P> {
    num_bytes: usize,
    phys_addr_lo: usize,
    phys_addr_hi: usize,
    _marker: PhantomData<P>,
}
```

Use this pattern to preserve intent across an API boundary.
Describe and validate the actual address, length, mapping, and access guarantees
separately when the operation depends on them.

### Prefer enum over trait objects for closed sets (`enum-over-dyn`) {#enum-over-dyn}

When the set of variants is known and closed,
an enum is often preferable to `Box<dyn Trait>`
for both performance and pattern-matching expressiveness. Named variants let
the type expose exactly the reset kinds this implementation supports, while
pattern matching makes each supported case explicit.

```rust,ignore
// Good — RustSBI reset requests use a closed set of named variants
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetType {
    Shutdown,
    ColdReboot,
    WarmReboot,
    VendorSpecific(u32),
}
```

This excerpt follows
[`firmware/prototyper/src/driver/reset/mod.rs`](https://github.com/rustsbi/rustsbi/blob/main/firmware/prototyper/src/driver/reset/mod.rs#L118-L127).

### Add module-level documentation for major components (`module-docs`) {#module-docs}

A module file that serves as
an important library, Runtime, Prototyper, or driver component
(e.g., subsystem entry point or major data structure)
should begin with a `//!` comment explaining:
1. What the module does
2. The key types it exposes
3. How it relates to neighboring modules

```rust,ignore
//! Definitions shared by all RPMI messages.
//!
//! [`MessageHeader`](crate::message::MessageHeader) and
//! [`EventHeader`](crate::message::EventHeader) store the specification's logical
//! 32-bit words. They do not choose a byte order: that belongs to the RPMI
//! transport. In particular, the shared-memory transport serializes its words
//! in little-endian order.
```

### Default to the narrowest visibility (`narrow-visibility`) {#narrow-visibility}

Start private,
then widen to `pub(super)`, `pub(crate)`, or `pub`
when a consumer outside the current scope needs access.
Use `pub` for a crate API consumed by other crates.

```rust,ignore
// Good — restricted to the parent module
pub(super) struct RegionAllocator<const MAX_LIVE_ALLOCATIONS: usize> {
    region: Range<usize>,
    allocations: [Range<usize>; MAX_LIVE_ALLOCATIONS],
    allocation_count: usize,
}

impl<const MAX_LIVE_ALLOCATIONS: usize> RegionAllocator<MAX_LIVE_ALLOCATIONS> {
    pub(super) fn new() -> Self {
        Self {
            region: 0..0,
            allocations: [const { 0..0 }; MAX_LIVE_ALLOCATIONS],
            allocation_count: 0,
        }
    }

    pub(super) fn initialize(&mut self, start_addr: usize, end_addr: usize) -> Result<(), ()> {
        if start_addr == 0 || start_addr >= end_addr || self.allocation_count != 0 {
            return Err(());
        }
        self.region = start_addr..end_addr;
        Ok(())
    }
}

// Bad — exported from the crate without an external API requirement
pub static HART_TABLE: HartTable = /* ... */;
```

Runtime uses `pub(crate)` for its hart table because Runtime modules share it
and the entry assembly refers to its symbol. See
[`firmware/runtime/src/hart/topology.rs`](https://github.com/rustsbi/rustsbi/blob/main/firmware/runtime/src/hart/topology.rs#L31-L52).


### Visibility modifiers encode intent, not just effect (`encode-intent-in-vis`) {#encode-intent-in-vis}

A plain `pub` says "export me as far as possible":
along its defining module path,
the item's _effective_ visibility is capped
by every enclosing module up to the crate root
(and a `pub use` elsewhere can re-export it around that cap entirely).
In a large workspace,
a `pub` item may sit deep in the module hierarchy,
so its effective visibility can be difficult to infer from the declaration alone.
Choose the narrowest visibility that matches the item's intended consumers:

* `pub` exposes an item through its public module path.
  Use it for a public crate API with an external consumer.
* `pub(crate)`, `pub(super)`, `pub(in super::super)`, and `pub(in crate::a)`
  mean "this item must never escape the named scope",
  even when an enclosing private module already restricts it further.

One exception is struct fields and union fields:
a `pub` field of a visibility-restricted struct or union is acceptable,
because the field sits only a few lines from the type's own modifier,
so its real visibility remains locally obvious.

This guideline is partially enforced by the rustc lint
[`unreachable_pub`](https://doc.rust-lang.org/rustc/lints/listing/allowed-by-default.html#unreachable-pub),
which flags any `pub` item not actually reachable from outside its crate.

### Qualify function calls with the parent module (`qualified-fn-imports`) {#qualified-fn-imports}

Qualify a free function or static through its parent module
when the module path adds useful context at the call site.
Direct imports are also clear when the name and local context identify the item.

Module qualification can serve two purposes:

1. The call site makes it clear
   that an imported item is being used,
   not a local one.
2. The module name provides context
   that complements the item name.

```rust,no_run
use crate::timer;

// Module-qualified function call keeps the subsystem visible
let time = timer::now();

// Module-qualified constant access keeps the configuration source visible
use crate::config;

let page_size = config::PAGE_SIZE;

// A direct import can make the call site harder to identify in a large module
use crate::timer::now;

let time = now();

// A direct constant import can hide which configuration owns the value
use crate::config::PAGE_SIZE;

let page_size = PAGE_SIZE;
```

Types, traits, and enum variants can be imported directly by name.
Apply the same call-site clarity test to free functions and constants.

### Use workspace dependencies (`workspace-deps`) {#workspace-deps}

For dependencies shared across workspace members, declare them
in the workspace `[workspace.dependencies]` table
and reference them with `.workspace = true`
in member crates.

```toml
# In the workspace root Cargo.toml
[workspace.dependencies]
fdt = "0.1.5"
riscv = { version = "0.16.1", default-features = false }

# In a member crate's Cargo.toml
[dependencies]
fdt = { workspace = true }
riscv = { workspace = true }
```

### Avoid boolean arguments (`no-bool-args`) {#no-bool-args}

When a boolean parameter selects between distinct operation modes,
consider separate methods or an enum whose variants name those modes.
Keep the boolean when it represents a simple option and the call site remains clear.

```rust
// Good — two separate functions
fn read(&self, buf: &mut [u8]) -> Result<usize> { ... }
fn read_nonblocking(&self, buf: &mut [u8]) -> Result<usize> { ... }

// Good — typed enum
#[repr(u32)]
enum IpiState {
    Clear = 0,
    Pending = 1,
}

fn write_msip(&self, hart_id: usize, value: IpiState) -> Result<()> {
    // ...
}

// Bad — boolean argument
fn read(&self, buf: &mut [u8], blocking: bool) -> Result<usize> { ... }
```
