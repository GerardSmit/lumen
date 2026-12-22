function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let a: number = x[i];
        let b: number = x[((i + 1) | 0)];
        let c: number = x[((i + 2) | 0)];
        let chosen: number = ((((((((a + b) | 0) + c) | 0) - (Math.min(a, (Math.min(b, c) | 0)) | 0)) | 0) - (Math.max(a, (Math.max(b, c) | 0)) | 0)) | 0);
        let outliers: number = ((((((((Math.abs(((a - chosen) | 0)) | 0) >= 12) ? 1 : 0)) | ((((Math.abs(((b - chosen) | 0)) | 0) >= 12) ? 2 : 0))) | 0) | ((((Math.abs(((c - chosen) | 0)) | 0) >= 12) ? 4 : 0))) | 0);
        (hash = Mix(Mix(hash, chosen), outliers));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([1, 13, 1, 0, 12, 24, 63, ((-64) | 0), 2, 5, 4, 3, ((-1) | 0), ((-1) | 0), ((-1) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490412;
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
