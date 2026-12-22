function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let ascents: Int32Array = new Int32Array(3);
    for (let block: number = 0; (((block + 1) | 0) < n); (block = ((block + 6) | 0))) {
        let end: number = (Math.min(n, ((block + 6) | 0)) | 0);
        let baseline: number = 0;
        let descent: number = 0;
        let used: number = 0;
        for (let i: number = block; (((i + 1) | 0) < end); (i = ((i + 2) | 0))) {
            let ascent: number = (Math.abs(x[i]) | 0);
            let below: number = x[((i + 1) | 0)];
            (ascents[(used++)] = ascent);
            (baseline = (Math.max(baseline, ascent) | 0));
            (descent = (Math.max(descent, below) | 0));
        }
        for (let j: number = 0; (j < used); (j = ((j + 1) | 0))) {
            (hash = Mix(hash, ((baseline - ascents[j]) | 0)));
        }
        (hash = Mix(hash, ((baseline + descent) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 6, 6]);
    let values: Int32Array = new Int32Array([5, 3, 2, 5, 7, ((-4) | 0), 4, 6, 0, ((-3) | 0), 1, ((-2) | 0), 0, ((-1) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490378;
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
