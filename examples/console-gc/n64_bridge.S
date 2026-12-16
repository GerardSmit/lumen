/* Adapt the SDK's O64 calls to the freestanding N32 module. Up to
   two 32-bit pointer parameters and a 32-bit integer result cross here.
   Both use a0/a1 and v0. Provide 16-byte alignment, preserve the original
   stack pointer, and cover the additional O64 floating-point saves. The
   clock is a zero-argument leaf which reads the CP0 count register. */
    .text
    .set noreorder
    .macro bridge name
    .globl n64_\name
    .ent n64_\name
n64_\name:
    move $8, $sp
    addiu $9, $zero, -16
    and $sp, $sp, $9
    addiu $sp, $sp, -80
    sd $8, 0($sp)
    sd $gp, 8($sp)
    sd $ra, 16($sp)
    sdc1 $f21, 24($sp)
    sdc1 $f23, 32($sp)
    sdc1 $f25, 40($sp)
    sdc1 $f27, 48($sp)
    sdc1 $f29, 56($sp)
    jal lumen_\name
    sdc1 $f31, 64($sp)
    ldc1 $f21, 24($sp)
    ldc1 $f23, 32($sp)
    ldc1 $f25, 40($sp)
    ldc1 $f27, 48($sp)
    ldc1 $f29, 56($sp)
    ldc1 $f31, 64($sp)
    ld $ra, 16($sp)
    ld $gp, 8($sp)
    ld $8, 0($sp)
    jr $ra
    move $sp, $8
    .end n64_\name
    .endm
    bridge gc_probe
    bridge arena_example
    bridge benchmark
#ifdef LUMEN_EXTRA_CASES
    bridge test_cases
#endif
