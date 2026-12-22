function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (block < n); (block = ((block + 9) | 0))) {
        let end: number = (Math.min(((block + 9) | 0), n) | 0);
        let included: number = 0;
        let excluded: number = 0;
        for (let i: number = block; (((i + 2) | 0) < end); (i = ((i + 3) | 0))) {
            let a: number = ((x[i] & 7) | 0);
            let b: number = ((x[((i + 1) | 0)] & 7) | 0);
            let first: number = (Math.min(a, b) | 0);
            let last: number = (Math.max(a, b) | 0);
            let bits: number = ((((((((1 << (((((last - first) | 0) + 1) | 0))) | 0)) - 1) | 0)) << first) | 0);
            if (((((x[((i + 2) | 0)] & 1) | 0)) !== 0)) {
                (excluded = ((excluded | bits) | 0));
            }
            else {
                (included = ((included | bits) | 0));
            }
        }
        (hash = Mix(Mix(hash, ((included & ((~excluded) | 0)) | 0)), ((included & excluded) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 9, 3, 3]);
    let values: Int32Array = new Int32Array([2, 5, 1, 0, 4, 0, 6, 1, 0, 7, 1, 1, 1, 4, 0, 0, 7, 1, 0, 7, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490627;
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
