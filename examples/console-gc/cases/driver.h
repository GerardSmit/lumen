/* Freestanding scalar ABI used by generated case drivers. Reading the
   corresponding union member preserves signed zero on both byte orders. */
typedef union {
    int I32;
    long long I64;
    float F32;
    double F64;
    unsigned U32;
    unsigned long long U64;
} Word;

/* SameValue distinguishes the signs of zero and accepts two NaNs.
   Strict numeric equality treats signed zeros as equal and NaNs as
   unequal. Compare bits to avoid floating-point exceptions on N64. */
static int equal_F64(Word a, Word b, int strict) {
    unsigned long long x = a.U64 << 1, y = b.U64 << 1;
    const unsigned long long inf = 0xffe0000000000000ULL;
    if (x > inf || y > inf)
        return !strict && x > inf && y > inf;
    return a.U64 == b.U64 || (strict && (x | y) == 0);
}

static int equal_F32(Word a, Word b, int strict) {
    unsigned x = a.U32 << 1, y = b.U32 << 1;
    const unsigned inf = 0xff000000u;
    if (x > inf || y > inf)
        return !strict && x > inf && y > inf;
    return a.U32 == b.U32 || (strict && (x | y) == 0);
}
