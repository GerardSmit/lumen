/* PSPSDK calls the entry points using MIPS EABI. The LLVM module
   uses O32. These functions take up to three word arguments in a0 through
   a2 and return an integer in v0. Provide the four O32 argument slots
   and preserve PSPSDK's global pointer. The clock callback is a zero
   argument leaf compiled with -G0. All double operations stay in O32. */
    .text
    .set noreorder
    .macro bridge name
    .globl psp_\name
    .ent psp_\name
psp_\name:
    addiu $sp, $sp, -24
    sw $gp, 16($sp)
    sw $ra, 20($sp)
    jal lumen_\name
    nop
    lw $ra, 20($sp)
    lw $gp, 16($sp)
    jr $ra
    addiu $sp, $sp, 24
    .end psp_\name
    .endm
    bridge gc_probe
    bridge arena_example
    bridge benchmark
#ifdef LUMEN_EXTRA_CASES
    bridge test_cases
#endif
