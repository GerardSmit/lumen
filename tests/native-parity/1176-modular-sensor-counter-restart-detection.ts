function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    if ((n === 0)) {
        return hash;
    }
    let before: number = ((x[0] & 31) | 0);
    let total: number = 0;
    let restarts: number = 0;
    for (let i: number = 1; (i < n); (i = ((i + 1) | 0))) {
        let after: number = ((x[i] & 31) | 0);
        let difference: number = (((((((after - before) | 0) + 32) | 0)) & 31) | 0);
        if ((difference > 13)) {
            (restarts = ((restarts + 1) | 0));
        }
        else {
            (total = ((total + difference) | 0));
        }
        (hash = Mix(Mix(Mix(hash, difference), total), restarts));
        (before = after);
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 5, 4, 3]);
    let values: Int32Array = new Int32Array([0, 28, 31, 0, 13, 27, 0, 13, 27, 8, 6, 0, 6]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490409;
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
