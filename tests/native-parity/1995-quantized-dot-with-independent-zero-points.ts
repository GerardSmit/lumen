function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 9) | 0) < n); (i = ((i + 10) | 0))) {
        let zeroA: number = x[i];
        let zeroB: number = x[((i + 1) | 0)];
        let dot: number = 0;
        for (let j: number = 0; (j < 4); (j = ((j + 1) | 0))) {
            (dot = ((dot + (Math.imul((((x[((((i + 2) | 0) + j) | 0)] - zeroA) | 0)), (((x[((((i + 6) | 0) + j) | 0)] - zeroB) | 0))) | 0)) | 0));
        }
        let requantized: number = Math.min(Math.max(((dot / 32) | 0), ((-128) | 0)), 127);
        (hash = Mix(Mix(hash, dot), requantized));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 10, 10, 10, 10]);
    let values: Int32Array = new Int32Array([3, ((-4) | 0), 9, 10, 3, ((-4) | 0), ((-1) | 0), 50, 5, 4, 0, 0, 64, 64, 64, 64, 64, 64, 64, 64, 0, 0, ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), 64, 64, 64, 64, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490618;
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
