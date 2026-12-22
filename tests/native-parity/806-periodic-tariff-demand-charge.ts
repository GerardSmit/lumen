function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (block < n); (block = ((block + 8) | 0))) {
        let end: number = (Math.min(((block + 8) | 0), n) | 0);
        let total: number = 0;
        let rolling: number = 0;
        let peak: number = 0;
        for (let i: number = block; (i < end); (i = ((i + 1) | 0))) {
            let load: number = (Math.abs(x[i]) | 0);
            (rolling = ((rolling + load) | 0));
            (total = ((total + load) | 0));
            if ((((i - block) | 0) >= 3)) {
                (rolling = ((rolling - (Math.abs(x[((i - 3) | 0)]) | 0)) | 0));
            }
            if ((((i - block) | 0) >= 2)) {
                (peak = (Math.max(peak, rolling) | 0));
            }
        }
        (hash = Mix(Mix(hash, (Math.imul(total, 2) | 0)), (Math.imul(peak, 5) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 2, 3, 9, 11]);
    let values: Int32Array = new Int32Array([99, 35, 22, 1, 2, 3, 46, 46, 46, 0, 0, 0, 0, 0, 60, 1, 2, 3, 4, 5, 6, 7, 8, 1, 4, 3]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489751;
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
