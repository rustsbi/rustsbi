# Startup and Handoff

### Publish shared state before releasing harts (`publish-before-release`) {#publish-before-release}

Initialize shared state completely before publishing it to other harts.
The publication mechanism must establish visibility for the readers that consume
that state. For atomic publication, pair a release operation with an acquire
operation that reads from it. Use an equivalent architectural synchronization
when assembly participates in the handoff. Calling an initialization function
before releasing a hart does not establish cross-hart visibility by itself.

Release a secondary hart only after the state it needs is initialized,
published, and reachable through the hart's entry path.

Trap-vector installation is a per-hart startup requirement. Its order depends
on which trap paths can run at each stage, so it has no universal position
relative to global state publication. Runtime installs the boot hart's startup
trap before coldboot publishes hart topology. See
[`firmware/runtime/src/boot/entry.rs`](https://github.com/rustsbi/rustsbi/blob/main/firmware/runtime/src/boot/entry.rs#L163-L179).

Hart-table publication uses a Release store for the entries pointer and Acquire
loads in readers. `locate_stack()` also executes `fence r, rw` before using the
hart's stack header. This RISC-V memory-ordering fence is a separate mechanism
from the Rust atomic Release/Acquire publication. See the
[`publication code`](https://github.com/rustsbi/rustsbi/blob/main/firmware/runtime/src/hart/topology.rs#L54-L105)
and the [`stack lookup fence`](https://github.com/rustsbi/rustsbi/blob/main/firmware/runtime/src/hart/topology.rs#L105-L145).

Before reviewing a startup path, identify each shared object, its writer, its
publication event, and the readers that acquire it. Then verify that each hart
installs a usable trap path before entering code that can trap. Check the actual
initialization and release sequence for that hart instead of inferring safety
from source-code call order alone.
