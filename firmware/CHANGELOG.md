# Changelog

All notable changes to this project will be documented in this file. See [conventional commits](https://www.conventionalcommits.org/) for commit guidelines.

---

## Unreleased

### Added

- Add SBI PMU event info query support to RustSBI Prototyper.
- Add Runtime `HartSet` and snapshot active RFENCE targets per hart in Prototyper so validation and rotated dispatch share one target set.
- Start SpacemiT K3 X100 and A100 harts through the cluster reset vectors and target-hart power controls.
- Implement SBI DBTR trigger installation, updates, removal, enable and disable in Prototyper, with hardware access in Runtime.
- Support SBI SSE software-injected events, S/HS double traps, and Sscofpmf PMU overflow events.
- Add Milk-V Pioneer (Sophgo SG2042) board configuration (`milkv-pioneer.toml`) with xtask layout and linker-script tests.
- Add a `#![forbid(unsafe_code)]` Synopsys DesignWare I2C controller driver and Sophgo SG2042 HWMON MCU SBI SRST reset backend.
- Support T-Head C9xx PMU overflow interrupt control in Prototyper and enable default PMU support on Sophgo SG2042.
- Add typed T-Head C9xx PMU CSRs `mcounterwen` (`0x7c9`), `mcounterinten` (`0x7ca`), and `mcounterof` (`0x7cb`) to `riscv-csr-spec`.
- Pin and validate Sophgo SG2042 ACLINT MSWI (`0x7094000000`, `16 KiB`) and coalesced MTIMER (`0x70ac000000`, `1 MiB`) MMIO deny regions from lower-privilege access using M-mode-only NAPOT PMP entries.
- Place `.text.trap` immediately after `.text.entry` in Prototyper and enable Runtime's T-Head C9xx TLB-flush trap workaround on Sophgo SG2042 harts.
- Add T-Head C9xx TLB-flush trap entry wrappers in Runtime (`boot::enable_trap_tlb_flush`) placed in `.text.trap`.
- Recognize the Sophgo SG2042 SoC capability on RV64 from an enabled `sophgo,sg2042` device-tree root.
- Support multi-node ACLINT MTIMER groups with shared timebase validation and T-Head C900 ACLINT MSWI/MTIMER bindings (`thead,c900-aclint-mswi`, `thead,c900-aclint-mtimer`) using 32-bit MMIO accesses to the lower and upper compare register halves.
- Give SBI adapters ownership of Runtime's `Timer` and `Ipi` services.
  Keep comparator programming, interrupt delivery, and optional CSR recovery in Runtime.
  Use typed CSR operations and shared Runtime error codes.
  Add timer-deadline and access-fault counter regression checks.
- Add RV32/RV64 QEMU checks for repeated interrupts into M-mode payloads.
- Add typed CSR read snapshots, write values, and field codecs.
- Add typed machine trap, configuration, and counter CSRs.
- Add typed supervisor trap, translation, timer, and state-enable CSRs.
- Add typed hypervisor and virtual-supervisor trap CSRs.
- Add typed debug-trigger and T-Head status CSRs.
- Recover registered machine faults through the common trap vector.
- Add test-kernel checks for user time permissions and supervisor trap metadata.
- Add PMU tests for load/store access-fault accounting.
- Add HS/VS routing tests and restrict pinned Miralis to its supported CPU extensions.
- Add typed RISC-V CSR definitions for `mhartid` and `mcounteren`.
- Build test-kernel as a position-independent executable and relocate its static pointers at startup.
- Release V821 boot0 ISP SRAM after switching to the firmware DRAM stack.
- Recognize the K3 AP SoC capability on RV64 from an enabled `spacemit,k3` device-tree root.
  Document the compatible and all K3 cores' RV64 architecture with pinned source and datasheet references.
- Group V821 vendor SBI extensions under `sbi::vendor::allwinner::v821` and
  publish them through the dispatcher's single optional vendor field.
- Add Avaota F1 build settings with target JSON and key loader DTB nodes documented inline.
- Support V821 AWBASE USB enable through the DTB-described DMA word-address bypass register.
- Support V821 Andes cache-maintenance SBI calls using the device-tree L2 cache window.
- Configure the V821 noncacheable physical alias through PMA15.
- Support the Avaota F1 noncacheable RAM alias in PMP while denying aliases of firmware memory.
- Discover and bind Andes PLMT timers and Sunxi PLICSW IPIs through the device tree.
- Describe V821 PLMT clock control and its noncacheable alias from the device-tree root compatible.
- Add configurable timer expiry acknowledgement while retaining explicit cancellation.
- Make Runtime's event, IPI, interrupt-controller and timer service interfaces available on host targets.
- Add a separate Sunxi WDT V105 reboot backend, discovering watchdog and RTC V203 GPRCM addresses from the device tree.
- Add test-kernel checks for misaligned accesses, trap register preservation and redirection.
- Add Runtime-owned trap handling, guarded CSR access, hart lifecycle and local storage.
- Support `--no-default-features` in firmware builds and track it in the build stamp.
- Add an Avaota F2 RV32 configuration and V861 reset-vector hart wake backend.
- Discover the shared Sunxi watchdog through `allwinner,sun20i-d1-wdt` and `allwinner,wdt-v104` device-tree nodes.
- Add independent syscon poweroff and reboot peripherals with device-tree discovery to RustSBI Prototyper.
- Add Allwinner F101 watchdog reboot support, requiring an enabled D1-compatible watchdog device-tree node.
- Add RV32 support to bench-kernel while preserving RV64 support.
- Add DBCN contract tests with deferred error reporting to the test kernel.
- Add RV32 support to RustSBI Prototyper and test-kernel while preserving RV64 support.
- Add Yuzuki Neko board configuration with an RV32 firmware jump target of `0x40000000`.
- Add SBI Collaborative Processor Performance Control extension support to RustSBI Prototyper.
- Add SBI Message Proxy extension support to RustSBI Prototyper.
- Add SBI Steal-time Accounting extension support to RustSBI Prototyper.
- Add SBI Debug Triggers extension support to RustSBI Prototyper.
- Add SBI Firmware Features extension support to RustSBI Prototyper.
- Add SBI Nested Acceleration extension support to RustSBI Prototyper.
- Add SBI Supervisor Software Events scaffolding to RustSBI Prototyper; the extension remains
  unavailable until supervisor context switching is implemented.
- Add AIA IMSIC IPI backend support for RustSBI Prototyper.
- Add SpacemiT K1 SoC platform support for RustSBI Prototyper, including OrangePi RV2 board configuration.

### Modified
- Pass embedded FDT bytes to `BootConfig::embedded_fdt` as a static slice so malformed sizes cannot read beyond the embedded file.
- Runtime no longer notifies the observer registered with `trap::set_exception_observer` of supervisor ecalls dispatched as SBI calls.
- Coalesce pending remote `FENCE.I` requests per inbox word in Runtime's remote fence service while preserving per-request observer notifications.
- Update mbench to 1db1b50 to enable all 16 L3 cache ways on EIC7700 boards before benchmarking.
- Replace Prototyper's fixed-depth spin-lock RFENCE queue with a lock-free remote fence service in Runtime (`fence::flush_remote`, `fence::set_observer`), so concurrent RFENCE calls no longer wait for queue locks or free slots.
- Skip menvcfg.DTE reads on harts without supervisor double-trap support when forwarding exceptions.
- Reuse the current RFENCE queue slot in Prototyper when a hart drains its incoming queue.
- Insert a new `/reserved-memory` node before other root children to speed up early Linux lookups.
- Avoid heap allocation for single DBTR installs and specialize shared-memory writes by supervisor word width.
- Write `stimecmp` without a local IRQ guard on RV64 and reject unrelated illegal CSR instructions before TIME decoding.
- Map the contiguous hart ID prefix directly to per-hart storage indices.
- Optimize self-only RFENCE and defer supervisor XLEN reads.
- Skip redundant hardware IPIs and avoid scanning harts for empty IPI masks.
- Share Runtime warmboot for hart starts and non-retentive resumes, removing the resume check from ordinary SBI ecalls.
- Reduce SBI call overhead for trap dispatch, timer programming, inactive firmware counters, SSE delivery and DBTR access.
- Select the highest-priority SSE event directly without building a candidate array.
- Encode SSE attributes at the supervisor word width without a per-attribute copy.
- Batch supervisor and RFENCE IPI notifications and send single-target supervisor IPIs without scanning the hart topology.
- Refine SBI error reporting for hart start and suspend.
- Use the never type for successful firmware resets.
- Dispatch non-virtualized supervisor ecalls directly and reuse the saved supervisor XLEN.
- Combine `mscratch` and `mstatus` reads and clears on Runtime trap entry.
- Skip per-target capability checks for remote FENCE.I and SFENCE.VMA without an ASID.
- Skip remote fence dispatch when the hart mask explicitly selects no harts.
- Cache the per-hart DBTR trigger count for repeated extension probes.
- Use XLEN-sized sentinel values in trap register tests.
- Keep per-hart Sstc detection in Runtime's timer service.
- Save integer return context and original trap metadata before Rust dispatch.
- Use typed fallible CSR access for Prototyper feature, trigger, and FWFT operations.
- Move T-Head MAEE control into Runtime.
- Enable S-mode CBO instructions only when each hart advertises `zicbom` or `zicboz`.
- Separate the selected DTB source from the next-stage destination, preserving
  the incoming address for embedded DTBs and supporting an explicit destination
  address and capacity. Check destination bounds before writing and document
  the loader's storage and lifetime requirements.
- Move firmware entry macros and startup assembly into Runtime.
- Read `mhartid` through typed CSR access while retaining Runtime hart validation.
- Write `mcounteren` through typed CSR access during trap initialization.
- Size per-hart stacks and software state from the enabled hart topology, and
  honor firmware hart-capacity and stack-size settings without configuring Runtime.
- Move Prototyper heap storage and the global allocation boundary into Runtime,
  keep first-fit placement in safe policy code, and remove the buddy dependency.
- Reduce repeated device-tree scans during hart, ISA, interrupt-controller, console, and PMU discovery.
- Initialize Smstateen before supervisor handoff, expose supported S-mode state, and clear lower-level state-enable registers.
- Resolve firmware Clippy warnings and use a named Runtime IPI error type.
- Split PMP logging ranges to avoid equal-operand comparisons in macro expansion.
- Move the IPI backend interface into a directory module.
- Keep complex trap branches out of the common entry prologue.
- Avoid full-context time reads for caller-saved destinations.
- Skip trap CSR recovery bookkeeping when emulating an instruction supplied in mtval with a direct device counter.
- Allow timer backends to provide direct counter words for CSR emulation without probing architecture CSRs.
- Reject CSRRS writes during read-only CSR emulation instead of silently treating them as reads.
- Omit x0 storage from trap frames while preserving register mapping and ABI stack alignment.
- Avoid locking side-effect-free timer reads while keeping comparator writes serialized.
- Inline Runtime MMIO reads and address validation into device access paths.
- Name Runtime interrupt enables by privilege mode and leave `stvec`/`sscratch` untouched on HSM entry.
- Reuse Runtime Sstc detection and skip firmware PMU bookkeeping when no PMU is installed.
- Preserve `mstatus` and declare all clobbers across guarded CSR and memory fault recovery.
- Split the test kernel into boot, platform, PMU, RFENCE, misaligned-access and trap modules.
- Compose SBI extensions in Prototyper over Runtime trap and hart mechanisms and independent devices.
- Size per-hart storage through Runtime configuration instead of Prototyper board settings.
- Build Avaota F2 with compile-time INFO logging and size optimization level `s` to reduce firmware size and startup time.
- Match escaped paths in generated firmware source tests on Windows.
- Use hyphen-separated board configuration filenames.
- Reuse mtval instruction bits for CSR read emulation, falling back to guarded instruction fetch.
- Enable V861 C907 MHCR bits 12 and 24 on both harts while preserving the remaining bootloader cache policy.
- Share the `SunxiWdtV104` reboot backend between D1-compatible and V104 watchdogs and remove the F101 fixed-address fallback.
- Complete pending remote fences across hart transitions and skip stopped harts in valid IPI masks.
- Count and forward access faults to supervisor mode, preserving the interrupted interrupt state.
- Accept standard firmware PMU events, including events that cannot occur on the current ISA.
- Support fixed PMU cycle and instruction counters without device-tree event mappings.
- Clear stale registers on HSM entry, including hart restart and non-retentive resume.
- Enable PBMTE for the C907 RV32 page-memory-type extension when the device tree advertises `svpbmt`.
- Reuse a firmware reservation that already covers the image to avoid a redundant DTB copy.
- Recognize the Allwinner T-Head PLIC compatible string.
- Recognize the V861 UART compatible string.
- Fix RV32 PMU counter-mask validation and skip the time counter when stopping selected counters.
- Clarify the SpacemiT P1 PMIC reset field and platform log naming.
- Probe Sstc per hart so old device trees do not prevent supervisor timer access.
- fix(prototyper): correct CBIE invalidate encoding (#275)
- Isolate RFence queues, completion counters and IPI flags to reduce cache-line contention.
- Avoid redundant RFence queue locks and share IPI backends without a global lock, preserving I/O ordering.
- Execute self RFence locally and validate selected IPI harts without ordinary-mask heap allocation.
- Skip inactive firmware PMU scans, iterate selected IPI harts and benchmark local RFence calls.
- Avoid RFence stalls by servicing local requests when a remote queue lock is busy.
- Skip instruction fetch on SBI return and add batched per-call latency benchmarks with SBI console output.
- Generalize CCI-550, derive per-hart availability and fix K1 setup, I/O ordering and HSM restart with PMU wakeup.
- Remove K1-only initialization logging from platform publication.
- Reuse generic UART backends for K1 and preserve the baud divisor when its clock rate is unknown.
- Enable T-Head PLIC supervisor access and configure Svpbmt from the device tree.
- Clear T-Head MAEE for standard RV32 or Svpbmt page tables.
- Replace Prototyper IPI devices with fallible `IpiBackend` windows and SBI-layer target validation.
- Replace Prototyper console devices with fallible, non-blocking `DbcnBackend` slice operations.
- Replace Prototyper reset devices with typed requests and a fallible `ResetBackend` interface.
- Forward unsupported misaligned loads to S-mode so Linux vector alignment probes do not panic.
- refactor(prototyper): unify build commands (#227)
- deps: update `sbi-spec` to version 0.0.10.
- test-kernel: update PMU flag parameter trait names.
- Refine CSR group comments.
- fix(prototyper): temporary PMU fix for possible S-mode DTB modification
- fix(prototyper): validate DBCN console shared memory range

### Removed
- Remove `IpiEvent::Rfence` from Runtime's public IPI event enum; RFENCE IPIs are now initialized and dispatched internally by Runtime.
- Limit downstream system boot CI to openRuyi, Asterinas, ArceOS, Zephyr, and seL4 Microkit.
- Remove Prototyper's fast-trap integration and unavailable NACL/SSE adapters.


### Fixed

- Hide machine-level ACLINT MTIMER and MSWI FDT nodes from the next stage when Prototyper uses IMSIC for IPIs, matching CLINT hiding.
- Initialize hart-local variables individually without copying across static allocations.
- Ignore inverted `riscv,event-to-mhpmcounters` ranges and ranges that reach the raw event space in RustSBI Prototyper; a malformed row can no longer shadow a valid counter mapping.
- Count RFENCE firmware PMU events only for requests sent to or received from another hart.
- Count only remote supervisor IPIs in the firmware PMU and account for each destination in a broadcast.
- Keep harts eligible for IPIs while resuming from non-retentive suspend.
- Probe PMP NAPOT `pmpaddr` readback on slot 0 to derive effective granularity and verify NAPOT entries on cores with hardwired-zero low `pmpaddr` bits such as T-Head C920.
- Validate PMP grain, address width, and required slots on each hart, then verify the installed layout by CSR readback.
- Report DBTR availability per hart and count slots that accept the requested control word.
- Clear Sscofpmf overflow flags when starting hardware performance counters.
- Clear pending, masked machine timer interrupts during hart initialization when a platform comparator is available.
- Gate `mstatus`/`vsstatus` `SDT` on `menvcfg.DTE`/`henvcfg.DTE` and `SPELP`/`MPELP` on `Zicfilp` (`FWFT` `LANDING_PAD`) support during Runtime trap redirection, avoiding false double traps and `mstatus[24:23]` (`VS`) corruption on cores without `Ssdbltrp`/`Zicfilp` such as T-Head C9xx (RVV 0.7.1).
- Emit `\r\n` in Prototyper M-mode `println!` so serial terminals without LF-to-CRLF mapping render line breaks cleanly.
- Align `BOOT_LOCK` and `BOOT_READY` to separate 64-byte cache lines and use a test-and-test-and-set pre-check in startup assembly to avoid false sharing and atomic contention on high-core-count SMP boots.
- Save each hart's `tp` in its stack header in assembly when selecting its stack.
- Raise the default `stack_size_per_hart` to 32 KiB: debug builds walk the device tree with frames that exceed the previous 16 KiB boot stack and silently corrupt adjacent memory.
- Keep machine software, timer, and external interrupts undelegated in `mideleg` when configuring the next stage, and reject platforms that hold those bits set.
- Return `SBI_ERR_NO_SHMEM` or `SBI_ERR_NOT_SUPPORTED` from MPXY channel stubs (FID #3–#7) instead of `SBI_ERR_FAILED`, matching SBI v3.0 while no channels are implemented.
- Accept RFENCE full-address-space requests with `size == usize::MAX` regardless of `start_addr`, matching SBI v3.0, and cover nonzero/unaligned starts in test-kernel.
- Probe PMU counters and skip unsupported events in test-kernel instead of assuming a fixed counter layout.
- Fix PMU counter discovery, configuration matching, start and stop to map logical indices to CSR offsets directly instead of compressing sparse counter sets, keeping firmware counters at or after index 3 so the fixed `cycle`/`time`/`instret` indices are never firmware counters.
- Report shared-memory base addresses above the native physical-address space as inaccessible in STA, DBTR and MPXY instead of invalid parameters, so RV32 supervisors are no longer blocked from using the upper address half as specified.
