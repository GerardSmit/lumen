function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let cdf: Int32Array = new Int32Array(8);
    cdf.fill(0);
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        (cdf[(((((x[i] + 64) | 0)) & 7) | 0)] = ((cdf[(((((x[i] + 64) | 0)) & 7) | 0)] + 1) | 0));
    }
    let first: number = 0;
    let accumulated: number = 0;
    for (let bin: number = 0; (bin < 8); (bin = ((bin + 1) | 0))) {
        (accumulated = ((accumulated + cdf[bin]) | 0));
        if ((first === 0)) {
            (first = accumulated);
        }
        (cdf[bin] = accumulated);
    }
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let rank: number = cdf[(((((x[i] + 64) | 0)) & 7) | 0)];
        let value: number = ((n === first) ? 0 : (((Math.imul(7, (((rank - first) | 0))) | 0) / (((n - first) | 0))) | 0));
        (hash = Mix(hash, value));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 5, 8, 4]);
    let values: Int32Array = new Int32Array([5, 5, 2, 2, 2, 7, 7, 1, 1, 1, 1, 4, 4, 5, 7, 6, 0, 1, 3]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489754;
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
