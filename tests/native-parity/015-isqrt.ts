function isqrtNewton(n: bigint): bigint {
    if (n < 2n) return n;
    let x = n;
    let y = BigInt.asUintN(64, x + 1n) / 2n;
    while (y < x) {
        x = y;
        y = (x + n / x) / 2n;
    }
    return x;
}

function isqrtBits(n: bigint): bigint {
    let result = 0n;
    let bit = 1n << 62n;
    while (bit > n) bit >>= 2n;
    while (bit !== 0n) {
        if (n >= result + bit) {
            n -= result + bit;
            result = (result >> 1n) + bit;
        } else result >>= 1n;
        bit >>= 2n;
    }
    return result;
}

function isqrtBinary(n: bigint): bigint {
    let lo = 0n;
    let hi = 1n << 32n;
    while (hi - lo > 1n) {
        const mid = lo + (hi - lo) / 2n;
        if (mid * mid <= n) lo = mid;
        else hi = mid;
    }
    return lo;
}

function main(): void {
    let sumNewton = 0n;
    let sumBits = 0n;
    let sumBinary = 0n;
    let mismatches = 0;
    let squares = 0;
    let state = 12345n;
    for (let i = 0; i < 120_000; i++) {
        state = BigInt.asUintN(64, state * 6364136223846793005n + 1442695040888963407n);
        const n = state >> BigInt(i % 40);
        const a = isqrtNewton(n);
        const b = isqrtBits(n);
        const c = isqrtBinary(n);
        sumNewton += a;
        sumBits += b;
        sumBinary += c;
        if (a !== b || b !== c) mismatches++;
    }
    for (let n = 1n; n <= 1_000_000n; n++) {
        const r = isqrtBits(n);
        if (r * r === n) squares++;
    }
    let pythagorean = 0;
    for (let a = 1n; a < 1000n; a++) {
        for (let b = a; b < 1000n; b++) {
            const square = a * a + b * b;
            const c = isqrtNewton(square);
            if (c * c === square) pythagorean++;
        }
    }
    console.log(sumNewton.toString());
    console.log(sumBits.toString());
    console.log(sumBinary.toString());
    console.log(mismatches);
    console.log(squares);
    console.log(pythagorean);
}

main();
