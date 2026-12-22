function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let bias: number = 0;
    let initialized: number = 0;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let code: number = ((x[i] & 3) | 0);
        let measured: number = x[((i + 1) | 0)];
        if ((code === 0)) {
            (bias = measured);
            (initialized = 1);
        }
        else {
            if ((code === 3)) {
                (initialized = 0);
                (bias = 0);
            }
            else {
                (hash = Mix(Mix(hash, initialized), ((measured - bias) | 0)));
            }
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 10, 4, 4, 4]);
    let values: Int32Array = new Int32Array([1, 10, 0, 7, 2, 11, 3, 5, 1, 7, 0, 0, 1, 0, 3, ((-12) | 0), 1, 6, ((-4) | 0), ((-3) | 0), 1, 4]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490371;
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
