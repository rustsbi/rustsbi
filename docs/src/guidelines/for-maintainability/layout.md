# Layout

### Organize code for top-down reading (`top-down-reading`) {#top-down-reading}

A source file should read from top to bottom.
Start with high-level entry points and core flow.
Move implementation details downward
so readers can understand the big picture first
before diving into low-level helpers.

Within each visibility group (e.g., a module),
order methods so that callers appear before callees where possible,
enabling the file to be read top to bottom.
Place public methods before private helpers.

### Group statements into logical paragraphs (`logical-paragraphs`) {#logical-paragraphs}

Within functions,
group related statements into logical paragraphs
separated by blank lines.
Each paragraph should represent one sub-step
of the function's overall purpose.

For long functions,
add a one-line summary comment
at the start of each paragraph
when the paragraph intent is not obvious.

### Use block expressions to scope temporary state (`block-expressions`) {#block-expressions}

Use block expressions
when temporary variables are only needed
to produce one final value.
This keeps temporary state local
and avoids leaking one-off names into outer scope.

```rust
// Good — intermediate values are scoped to the block
let prober_generics = {
    let mut ans = generics.clone();
    let lifetime = Lifetime::new("'_lt", Span::mixed_site());
    ans.params
        .insert(0, GenericParam::Lifetime(LifetimeParam::new(lifetime)));
    ans
};

// Bad — the final alias adds no meaning to the value
let mut encoded_bits = 0usize;
for bit in source_bits {
    encoded_bits |= 1 << bit;
}
let register_value = encoded_bits;
write_register(register_value)?;
```

### Minimize nesting (`minimize-nesting`) {#minimize-nesting}

Minimize nesting depth.
Code nested more than three levels deep
should be reviewed for refactoring opportunities.
Each nesting level multiplies the reader's cognitive load.

Techniques for flattening nesting:
- Early returns and guard clauses for error paths.
- `let...else` to collapse `if let` chains.
- The `?` operator for error propagation.
- `continue` to skip loop iterations.
- Extracting the nested body into a helper function.

The normal/expected code path
should be the first visible path;
error and edge cases
should be handled and dismissed early.

```rust
pub(crate) fn hart_privilege_checked(hart_id: usize) -> bool {
    let Ok(hart) = HartId::from_raw(hart_id) else {
        return false;
    };
    PLATFORM
        .get()
        .is_some_and(|platform| platform.privilege_checked[hart.index()].load(Ordering::Acquire))
}
```

### Introduce explaining variables (`explain-variables`) {#explain-variables}

Break down complex expressions
by assigning intermediate results to well-named variables.
An explaining variable turns an opaque expression
into self-documenting code:

```rust
// Good — each step names the state it computes
pub fn alloc(&mut self) -> Result<u32, PmpError> {
    let available = self.alloc_mask & !self.pmp_slots;
    if available == 0 {
        return Err(PmpError::NoFreeSlot);
    }
    let index = available.trailing_zeros();
    self.pmp_slots |= 1u64 << index;
    Ok(index)
}

// Bad — reader must parse both conditions inside the assertion
debug_assert!(addr % PAGE_SIZE == 0 && addr < max_addr);
```

The allocation example follows the single-threaded `PMPSlotAllocator` in
`library/pmpm`. Its bitmap is an ordinary `u64` updated through `&mut self`;
atomic operations would describe a different implementation.
