// Machine-mode startup ceremony: from the architectural reset vector to
// safe Rust policy. Runtime's `#[entry]` macro wraps this file into the
// `_start` entry point; steps are marked inline.
//
// The .L_reloc_flag / .L_bss_ready words are read before BSS is cleared, so
// they must live in .text.entry (loaded content), not in BSS.

.option arch, +a

// 1. Mask all interrupts, zero tp (pre-topology sentinel), and install
//    Runtime's stack-independent fail-stop vector.
csrw    mie, zero
csrw    mscratch, zero
mv      tp, zero
.option push
.option norelax
lla     t0, {early_vector}
.option pop
csrw    mtvec, t0

// 2. Elect a bootstrap hart: the first hart to arrive wins the race
//    (amoadd returns the previous value; nonzero means another hart won).
    lla      t0, .L_reloc_flag
    li       t1, 1
    amoadd.w t0, t1, 0(t0)
    bnez     t0, .L_wait_bss
    call     {relocation_update}

// 3. The elected hart zeroes BSS and releases the bss-ready signal.
    lla     t0, sbi_bss_start
    lla     t1, sbi_bss_end
.L_bss_loop:
    bgeu    t0, t1, .L_bss_done
.if {XLEN} == 64
    sd      zero, 0(t0)
    addi    t0, t0, 8
.else
    sw      zero, 0(t0)
    addi    t0, t0, 4
.endif
    j       .L_bss_loop
.L_bss_done:
    lla     t0, .L_bss_ready
    li      t1, 1
    amoadd.w.rl t0, t1, 0(t0)
    j       .L_enter_bootstrap

// 4. Secondary harts wait for the bss-ready signal.
.L_wait_bss:
    lla     t0, .L_bss_ready
    lw      t0, 0(t0)
    beqz    t0, .L_wait_bss
    fence   r, rw

// 5. Serialize boot candidates on the linker-owned stack. The relocation
//    winner need not be the boot hart designated by fw_dynamic.
.L_enter_bootstrap:
    csrr    s1, mhartid
    mv      s2, a1
    mv      s3, a2
.L_bootstrap_loop:
    la      t0, {boot_ready}
    lw      t1, 0(t0)
    bnez    t1, .L_secondary
    la      t0, {boot_lock}
    lw      t1, 0(t0)
    bnez    t1, .L_bootstrap_loop
    li      t1, 1
    amoswap.w.aq t1, t1, 0(t0)
    bnez    t1, .L_bootstrap_loop
    // Recheck after acquiring the lock: the owner may have published while
    // this hart was attempting to acquire it.
    la      t0, {boot_ready}
    lw      t1, 0(t0)
    bnez    t1, .L_release_lock
    la      sp, {boot_stack}
    li      t0, {stack_size} - 16
    add     sp, sp, t0
    mv      a0, s1
    mv      a1, s2
    mv      a2, s3
    call    {bootstrap}
    beqz    a0, .L_release_lock
    // Discovery's Rust frames are dead before BOOT_READY releases anyone.
    call    {locate_stack}
    la      t0, {boot_ready}
    li      t1, 1
    amoswap.w.rl zero, t1, 0(t0)
    li      a0, 1
    j       .L_enter_main
.L_release_lock:
    la      t0, {boot_lock}
    amoswap.w.rl zero, zero, 0(t0)
.L_wait_ready:
    la      t0, {boot_ready}
    lw      t1, 0(t0)
    beqz    t1, .L_wait_ready
.L_secondary:
    fence   r, rw
    call    {locate_stack}
    li      a0, 0
.L_enter_main:
    call    {main}
    j       {early_vector}
    .balign  4

.L_reloc_flag: // boot hart race signal word.
  .word    0
.L_bss_ready: // bss ready signal word.
  .word    0
