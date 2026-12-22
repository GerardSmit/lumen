interface State {
    value: bigint;
}

function splitMix64(state: State): bigint {
    state.value = BigInt.asUintN(64, state.value + 0x9E3779B97F4A7C15n);
    let z = state.value;
    z = BigInt.asUintN(64, (z ^ (z >> 30n)) * 0xBF58476D1CE4E5B9n);
    z = BigInt.asUintN(64, (z ^ (z >> 27n)) * 0x94D049BB133111EBn);
    return z ^ (z >> 31n);
}

function xorshift128Plus(state: BigUint64Array): bigint {
    let s1 = state[0];
    const s0 = state[1];
    state[0] = s0;
    s1 = BigInt.asUintN(64, s1 ^ (s1 << 23n));
    state[1] = s1 ^ s0 ^ (s1 >> 17n) ^ (s0 >> 26n);
    return BigInt.asUintN(64, state[1] + s0);
}

function pcg32(state: State): number {
    const old = state.value;
    state.value = BigInt.asUintN(64, old * 6364136223846793005n + 1442695040888963407n);
    const xorshifted = Number((((old >> 18n) ^ old) >> 27n) & 0xFFFFFFFFn);
    const rot = Number(old >> 59n);
    return ((xorshifted >>> rot) | (xorshifted << (-rot & 31))) >>> 0;
}

function main(): void {
    const draws = 5000000;
    const sm = {value: 42n};
    const xs = new BigUint64Array(2);
    xs[0] = splitMix64(sm);
    xs[1] = splitMix64(sm);
    const pcg = {value: 0x853C49E6748FEA9Bn};
    const histogram = new Int32Array(16);
    let inside = 0;
    let mix = 0n;
    for (let i = 0; i < draws; i++) {
        const a = splitMix64(sm);
        const b = xorshift128Plus(xs);
        const c = pcg32(pcg);
        histogram[c >>> 28]++;
        const x = a >> 33n;
        const y = b >> 33n;
        if (x * x + y * y < (1n << 62n)) inside++;
        mix ^= BigInt.asUintN(64, a + (b << 1n) + BigInt(c));
        mix = BigInt.asUintN(64, (mix << 7n) | (mix >> 57n));
    }
    let lo = draws;
    let hi = 0;
    for (let i = 0; i < histogram.length; i++) {
        if (histogram[i] < lo) lo = histogram[i];
        if (histogram[i] > hi) hi = histogram[i];
    }
    console.log(inside);
    console.log(mix.toString());
    console.log(lo);
    console.log(hi);
    console.log(pcg.value.toString());
}

main();
