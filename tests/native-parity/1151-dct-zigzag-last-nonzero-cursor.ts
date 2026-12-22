function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let zigzag: Int32Array = new Int32Array([0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15]);
    for (let block: number = 0; (block < n); (block = ((block + 16) | 0))) {
        let zeroRun: number = 0;
        let used: number = 0;
        for (let i: number = 0; (i < 16); (i = ((i + 1) | 0))) {
            let position: number = ((block + zigzag[i]) | 0);
            let value: number = ((position < n) ? ((x[position] / 8) | 0) : 0);
            if ((value === 0)) {
                (zeroRun = ((zeroRun + 1) | 0));
            }
            else {
                (hash = Mix(Mix(hash, zeroRun), value));
                (zeroRun = 0);
                (used = ((used + 1) | 0));
            }
        }
        (hash = Mix(Mix(hash, used), zeroRun));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 5, 16, 16]);
    let values: Int32Array = new Int32Array([0, 0, 16, 24, 0, ((-8) | 0), 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0, 16, 0, 0, 8, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490446;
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
