function fibMod(n: number, m: number): number {
    let a = 0;
    let b = 1;
    for (let i = 0; i < n; i++) {
        const t = (a + b) % m;
        a = b;
        b = t;
    }
    return a;
}

function pisano(m: number): number {
    let a = 0;
    let b = 1;
    for (let i = 1; ; i++) {
        const t = (a + b) % m;
        a = b;
        b = t;
        if (a === 0 && b === 1) return i;
    }
}

function fibPair(n: bigint, m: bigint): [bigint, bigint] {
    if (n === 0n) return [0n, 1n];
    const [a, b] = fibPair(n / 2n, m);
    const c = a * ((2n * b + m - a) % m) % m;
    const d = (a * a + b * b) % m;
    return n % 2n === 0n ? [c, d] : [d, (c + d) % m];
}

function main(): void {
    const m = 1_000_000_007;
    const modulus = BigInt(m);
    const linear = fibMod(8_000_000, m);
    let pisanoSum = 0;
    let pisanoMax = 0;
    for (let k = 2; k <= 2000; k++) {
        const period = pisano(k);
        pisanoSum += period;
        pisanoMax = Math.max(pisanoMax, period);
    }
    let doubling = 0n;
    for (let n = 1n; n <= 100_000n; n++) {
        const [f] = fibPair(n * 1_000_003n, modulus);
        doubling ^= f + n;
    }
    const [check] = fibPair(8_000_000n, modulus);
    let t0 = 0;
    let t1 = 0;
    let t2 = 1;
    for (let i = 0; i < 10_000_000; i++) {
        const t3 = (t0 + t1 + t2) >>> 0;
        t0 = t1;
        t1 = t2;
        t2 = t3;
    }
    console.log(linear);
    console.log(check.toString());
    console.log(pisanoSum);
    console.log(pisanoMax);
    console.log(doubling.toString());
    console.log(t2);
}

main();
