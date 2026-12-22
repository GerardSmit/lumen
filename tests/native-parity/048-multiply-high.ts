function wyMix(a: bigint, b: bigint): bigint {
    const product = a * b;
    return BigInt.asUintN(64, product) ^ (product >> 64n);
}

function multiplyHigh(x: bigint, range: bigint): bigint {
    return (x * range) >> 64n;
}

function main(): void {
    const count = 6000000;
    const increment = 0xA0761D6478BD642Fn;
    let seed = increment;
    const buckets = new Int32Array(10);
    let acc = 0n;
    let dice = 0;
    for (let i = 0; i < count; i++) {
        seed = BigInt.asUintN(64, seed + increment);
        const r = wyMix(seed, seed ^ 0xE7037ED1A0B428DBn);
        buckets[Number(multiplyHigh(r, 10n))]++;
        dice += Number(multiplyHigh(BigInt.asUintN(64, r * 0x9E3779B97F4A7C15n), 6n)) + 1;
        acc ^= multiplyHigh(r, BigInt.asUintN(64, BigInt(i) * 0x2545F4914F6CDD1Dn + 1n));
    }
    let lo = count;
    let hi = 0;
    for (let i = 0; i < buckets.length; i++) {
        if (buckets[i] < lo) lo = buckets[i];
        if (buckets[i] > hi) hi = buckets[i];
    }
    const max = 0xFFFFFFFFFFFFFFFFn;
    console.log(acc.toString());
    console.log(dice);
    console.log(lo);
    console.log(hi);
    console.log(multiplyHigh(max, max).toString());
}

main();
