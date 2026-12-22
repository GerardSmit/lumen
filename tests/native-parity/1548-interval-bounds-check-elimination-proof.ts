function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 5) | 0) < n); (i = ((i + 6) | 0))) {
        let low: number = (Math.min(x[i], x[((i + 1) | 0)]) | 0);
        let high: number = (Math.max(x[i], x[((i + 1) | 0)]) | 0);
        let guardLow: number = (Math.min(x[((i + 2) | 0)], x[((i + 3) | 0)]) | 0);
        let guardHigh: number = (Math.max(x[((i + 2) | 0)], x[((i + 3) | 0)]) | 0);
        let narrowedLow: number = (Math.max(low, guardLow) | 0);
        let narrowedHigh: number = (Math.min(high, guardHigh) | 0);
        let length: number = (((Math.abs(x[((i + 5) | 0)]) | 0) + 1) | 0);
        let offset: number = x[((i + 4) | 0)];
        let outcome: number = ((narrowedLow > narrowedHigh) ? ((-1) | 0) : (((((narrowedLow + offset) | 0) >= 0) && (((narrowedHigh + offset) | 0) < length)) ? 1 : 0));
        (hash = Mix(hash, outcome));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 6, 6, 6, 6]);
    let values: Int32Array = new Int32Array([0, 10, 5, 7, 0, 6, 0, 10, 5, 5, 0, 5, 0, 2, 4, 6, 0, 10, ((-5) | 0), 5, ((-2) | 0), 2, 2, 4, ((-5) | 0), 5, ((-2) | 0), 2, 1, 4]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491069;
    let block: Int32Array = new Int32Array(147);
    for (let length: number = 21; (length <= block.length); (length = ((length + 1) | 0))) {
        for (let i: number = 0; (i < length); (i = ((i + 1) | 0))) {
            (state = ((state ^ ((state << 13) >>> 0)) >>> 0));
            (state = ((state ^ ((state >>> 17) >>> 0)) >>> 0));
            (state = ((state ^ ((state << 5) >>> 0)) >>> 0));
            (block[i] = (((((((((state >>> 8) >>> 0)) % 129) >>> 0)) | 0) - 64) | 0));
        }
        (checksum = Mix(checksum, (Run(block.subarray(0, (0 + length))) | 0)));
    }
    console.log(String(checksum));
    return;
}

main();
