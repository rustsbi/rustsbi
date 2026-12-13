# Naming

### Be descriptive (`descriptive-names`) {#descriptive-names}

Choose names that convey meaning at the point of use.
Avoid single-letter names and ambiguous abbreviations.
Prefer full words over cryptic shorthand
so that readers do not need surrounding context
to understand a variable's purpose.
Prefer names that are as short as possible
while still being unambiguous at the point of use.

### Be accurate (`accurate-names`) {#accurate-names}

Avoid confusing names.
If a name can be misread
to imply the wrong meaning, behavior, or side effects,
it must be corrected immediately.

```rust,ignore
// Good — clearly a count (`num_ids`) next to the collection it counts (`hart_files`)
/// Machine-level IMSIC resources selected from the Platform Description.
pub(crate) struct ImsicInfo {
    pub(crate) layout: ImsicAddressLayout,
    pub(crate) num_ids: u16,
    pub(crate) ipi_iid: Iid,
    pub(crate) hart_files: Vec<DeviceRegisterRange>,
}
// Bad — `ids` suggests a collection rather than a count
pub(crate) struct ImsicInfo {
    pub(crate) layout: ImsicAddressLayout,
    pub(crate) ids: u16,
    pub(crate) ipi_iid: Iid,
    pub(crate) hart_files: Vec<DeviceRegisterRange>,
}
```

Choose verbs that reflect the actual work being done.

The name `read_ind` states that the function performs an indirect CSR read.
The shorter name `ind` leaves the operation unclear. When documenting an unsafe
API, include its `# Safety` conditions as described in
  [`document-safety-conds`](../for-development/memory-safety.md#document-safety-conds).

```rust,ignore
// Good — implies an O(n) collection pass over the device tree
/// Reads hart topology and features, retaining CPU interrupt wiring for IMSIC discovery.
pub(super) fn discover(
    board: &mut BoardInfo,
    platform: &PlatformView<'_>,
) -> Result<Vec<CpuInterruptController>> {
    // ...
}

// Bad — sounds like a simple accessor rather than device-tree discovery
pub(super) fn get_all(
    board: &mut BoardInfo,
    platform: &PlatformView<'_>,
) -> Result<Vec<CpuInterruptController>> {
    // ...
}
```

### Use assertion-style boolean names (`bool-names`) {#bool-names}

Boolean variables and functions
should read as assertions of fact.
Use `is_`, `has_`, `can_`, `should_`, `was_`,
or `needs_` prefixes.
Never use negated names
(`is_not_empty`, `no_error`);
prefer the positive form
(`is_empty`, `ok` or `succeeded`).
A bare name like `found`, `done`, or `ready`
is acceptable when the context is unambiguous.

```rust
// Good — reads as an assertion and checks both range ends
#[inline]
pub fn is_mem_overlap(&self, addr: usize, len: usize) -> bool {
    if self.len == 0 || len == 0 {
        return false;
    }
    let Some(self_end) = self.addr.checked_add(self.len) else {
        return true;
    };
    let Some(target_end) = addr.checked_add(len) else {
        return true;
    };
    addr < self_end && self.addr < target_end
}

// Bad — verb suggests an action, not a query
fn check_permission(&self, perm: Permission) -> bool { ... }
// Bad — negated name
let is_not_empty = !buf.is_empty();
```
