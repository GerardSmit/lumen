/* Test-only stack for the timed region. The caller paints exactly this
   reservation, switches back before inspecting it, and keeps SDK printing
   outside the sample. No probing or writing below the process stack.
   The owner thread cannot reenter the measurement. */
#ifndef LUMEN_DEVICE_H
#define LUMEN_DEVICE_H

enum { LUMEN_STACK_BYTES = 8192, LUMEN_STACK_GUARD = 256 };
/* devkitARM places .sbss in external work RAM. The extra stack would
   consume the space reserved for the GBA SDK caller in internal RAM. */
#ifdef LUMEN_GBA
__attribute__((section(".sbss.lumen_device_stack")))
#endif
static volatile unsigned char device_stack[LUMEN_STACK_BYTES] __attribute__((aligned(16)));
static unsigned char device_codes[64];
static unsigned device_count;
static uint32_t device_peak, device_stack_used;
static uint32_t device_stage, device_poll, device_finish, device_frame;
static uint32_t device_start;

static void device_max(uint32_t *peak, uint32_t value) {
    if (value > *peak) *peak = value;
}

#ifndef LUMEN_TEST_CLOCK
#define LUMEN_TEST_CLOCK ticks
#endif

/* Modulo arithmetic matches the benchmark timer contract. No measured
   interval may reach the clock's wrap time. */
static void device_end_stage(void) {
    uint32_t end = LUMEN_TEST_CLOCK();
    device_max(&device_stage, end - device_start);
    device_start = end;
}

static unsigned char device_mark(unsigned i) {
    return (unsigned char)(0xa5u ^ i ^ (i >> 8));
}

extern void lumen_test_on_stack(volatile unsigned char *top, void (*run)(void));

/* Preserve registers required by each SDK's C ABI. Use a register for the
   entry address to avoid any assumptions about symbol decoration. */
#if defined(__arm__)
/* BX enters Thumb or ARM according to the low bit of the C function.
   Keep the trampoline in ARM state, including on ARMv4T. */
__asm__(".pushsection .text.lumen_test_on_stack,\"ax\",%progbits\n"
        ".arm\n.p2align 2\n.global lumen_test_on_stack\n"
        ".type lumen_test_on_stack,%function\nlumen_test_on_stack:\n"
        "  stmdb sp!, {r4, lr}\n"
        "  mov r4, sp\n"
        "  mov sp, r0\n"
        "  mov lr, pc\n"
        "  bx r1\n"
        "  mov sp, r4\n"
        "  ldmia sp!, {r4, lr}\n"
        "  bx lr\n"
        ".popsection\n"
#ifdef __thumb__
        ".thumb\n"
#endif
);
#elif defined(__powerpc__) || defined(__PPC__)
__asm__(".pushsection .text.lumen_test_on_stack,\"ax\"\n"
        ".p2align 2\n.global lumen_test_on_stack\nlumen_test_on_stack:\n"
        "  mflr 0\n"
        "  stwu 1,-32(1)\n"
        "  stw 0,28(1)\n"
        "  mr 0,1\n"
        "  mr 1,3\n"
        "  stwu 0,-32(1)\n"
        "  mtctr 4\n"
        "  bctrl\n"
        "  lwz 1,0(1)\n"
        "  lwz 0,28(1)\n"
        "  mtlr 0\n"
        "  addi 1,1,32\n"
        "  blr\n"
        ".popsection\n");
#elif defined(__mips__)
#ifdef LUMEN_N64
#define TEST_SAVE "sd "
#define TEST_LOAD "ld "
#else
#define TEST_SAVE "sw "
#define TEST_LOAD "lw "
#endif
__asm__(".pushsection .text.lumen_test_on_stack,\"ax\"\n"
        ".set push\n.set noreorder\n.p2align 2\n.global lumen_test_on_stack\n"
        "lumen_test_on_stack:\n"
        "  addiu $sp,$sp,-32\n"
        TEST_SAVE "$ra,0($sp)\n"
        TEST_SAVE "$16,8($sp)\n"
        TEST_SAVE "$gp,16($sp)\n"
        "  move $16,$sp\n"
        "  move $25,$5\n"
        "  jalr $25\n"
        "  addiu $sp,$4,-64\n"
        "  move $sp,$16\n"
        TEST_LOAD "$ra,0($sp)\n"
        TEST_LOAD "$16,8($sp)\n"
        TEST_LOAD "$gp,16($sp)\n"
        "  jr $ra\n"
        "  addiu $sp,$sp,32\n"
        ".set pop\n.popsection\n");
#undef TEST_SAVE
#undef TEST_LOAD
#elif defined(__m68k__)
__asm__(".pushsection .text.lumen_test_on_stack,\"ax\"\n"
        ".even\n.global lumen_test_on_stack\nlumen_test_on_stack:\n"
        "  move.l %a2,-(%sp)\n"
        "  move.l %sp,%a2\n"
        "  move.l 12(%a2),%a0\n"
        "  move.l 8(%a2),%sp\n"
        "  jsr (%a0)\n"
        "  move.l %a2,%sp\n"
        "  move.l (%sp)+,%a2\n"
        "  rts\n"
        ".popsection\n");
#else
#error "No SDK test stack for this architecture"
#endif

static void device_measure(void (*run)(void)) {
    for (unsigned i = 0; i < LUMEN_STACK_BYTES; ++i)
        device_stack[i] = device_mark(i);
#ifdef __NDS__
    cpuStartTiming(0);
#endif
    device_start = LUMEN_TEST_CLOCK();
    lumen_test_on_stack(device_stack + LUMEN_STACK_BYTES, run);
#ifdef __NDS__
    cpuEndTiming();
#endif
    unsigned i = 0;
    while (i < LUMEN_STACK_BYTES && device_stack[i] == device_mark(i)) ++i;
    device_stack_used = LUMEN_STACK_BYTES - i;
    if (i < LUMEN_STACK_GUARD || !device_stack_used || !device_peak || !device_stage)
        device_codes[0] = 251;
}

#endif
