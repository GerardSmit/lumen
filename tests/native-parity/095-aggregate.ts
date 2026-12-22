function aggregate<T, R>(source: Iterable<T>, seed: R, next: (state: R, item: T) => R): R { for (const item of source) seed = next(seed, item); return seed; }

function aggregateFirst<T>(source: Iterable<T>, next: (state: T, item: T) => T): T {
    let state!: T;
    let started = false;
    for (const item of source) {
        if (started) state = next(state, item);
        else { state = item; started = true; }
    }
    if (!started) throw new RangeError("Empty sequence");
    return state;
}

const N: number = 1000000;

const Reps: number = 20;

const Mod: number = 1000003;

function main(): void {
    let data: Int32Array = new Int32Array(N);
    let state: number = 31337;
    for (let i: number = 0; (i < N); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1103515245) >>> 0) + 12345) >>> 0));
        (data[i] = (((((((state >>> 16) >>> 0)) % 1000) >>> 0)) | 0));
    }
    let hashSum: bigint = BigInt(0);
    let peakSum: bigint = BigInt(0);
    let lastHash: number = 0;
    for (let rep: number = 0; (rep < Reps); (rep = ((rep + 1) | 0))) {
        (lastHash = aggregate(data, rep, (acc: number, x: number) => (((((((Math.imul(acc, 31) | 0) + x) | 0)) % Mod) | 0))));
        (hashSum = BigInt.asIntN(64, (hashSum + BigInt(lastHash))));
        let peak: number = aggregateFirst(data, (a: number, b: number) => (((((a + rep) | 0) > b) ? a : b)));
        (peakSum = BigInt.asIntN(64, (peakSum + BigInt(peak))));
    }
    console.log(String(hashSum));
    console.log(String(peakSum));
    console.log(String(lastHash));
    return;
}

main();
