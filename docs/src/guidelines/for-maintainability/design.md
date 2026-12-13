# Design

### Give each unit a single responsibility (`single-responsibility`) {#single-responsibility}

Give each module, type, and function a cohesive responsibility.
Judge that responsibility by the invariants, policy, or behavior the unit owns
and by the reasons it is likely to change.
Words such as "and" or "or" in a description can help identify a question
for review, but they do not establish a design problem by themselves.

This applies at every scale:

- **Functions** should make one operation easy to follow.
  A Prototyper SBI handler may validate an SBI request, map errors, and call a
  Runtime service when those steps together implement that SBI operation.
  Extract a helper when it owns a separate invariant, has a useful independent
  contract, or is reused.
- **Modules and files** should group code by ownership and responsibility.
  Runtime owns the minimum mechanisms and checks required for machine-level
  invariants. Prototyper owns SBI semantics and platform policy. A platform
  driver owns device-specific operations behind the interfaces used by the
  surrounding layer. Split code when these ownership boundaries or change
 reasons diverge.

The Runtime/Prototyper boundary is a useful responsibility check.
For example, a platform policy decision belongs in Prototyper when it is not
needed to preserve a Runtime invariant. A check belongs in Runtime when its
omission could violate a machine-level safety invariant, even if the check uses
safe Rust.

### Hide details behind interfaces (`information-hiding`) {#information-hiding}

Hide details behind well-defined interfaces.
A module's public surface should contain
only what its consumers need.
Internal data structures, helper types,
and bookkeeping fields should remain private,
and representation choices should remain private unless consumers rely on them.
Public documentation should describe observable behavior and stable contracts,
including relevant SBI, hardware, safety, and synchronization conditions.
Document an implementation choice when it is part of such a contract.

### Be open for extension, closed for modification (`open-closed`) {#open-closed}

Stable modules and APIs should be
open to extension
but closed to breaking modification.
Prefer adding new behavior
through existing interfaces
(traits, enums, and pluggable components)
instead of repeatedly editing established call paths.
Do not introduce extension points preemptively;
add them when there is a concrete extension need.

### Aim for loose coupling and strong cohesion (`coupling-cohesion`) {#coupling-cohesion}

Connections between modules should be
small, visible, and flexible.
Within a module, every part should contribute
to a single, well-defined purpose.

### Be consistent (`consistency`) {#consistency}

Do similar things the same way throughout the codebase.
Consistency reduces surprise and cognitive load
even when neither approach is objectively superior.
When a convention already exists, follow it;
do not introduce a competing convention
without compelling justification.
