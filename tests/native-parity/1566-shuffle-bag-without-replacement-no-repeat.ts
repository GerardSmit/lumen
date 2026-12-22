function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let bag: number = 31;
    let previous: number = ((-1) | 0);
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        if ((bag === 0)) {
            (bag = 31);
        }
        let allowed: number = ((previous < 0) ? bag : ((bag & ((~(((1 << previous) | 0))) | 0)) | 0));
        let size: number = 0;
        for (let k: number = 0; (k < 5); (k = ((k + 1) | 0))) {
            (size = ((size + (((((allowed >> k) | 0)) & 1) | 0)) | 0));
        }
        let choice: number = (((Math.abs(x[i]) | 0) % size) | 0);
        for (let k: number = 0; (k < 5); (k = ((k + 1) | 0))) {
            if ((((((allowed & (((1 << k) | 0))) | 0)) !== 0) && ((choice--) === 0))) {
                (previous = k);
                (bag = ((bag & ((~(((1 << k) | 0))) | 0)) | 0));
                break;
            }
        }
        (hash = Mix(Mix(hash, previous), bag));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 10, 7, 7]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 4, 3, 2, 1, 0, 0, 1, 9, 9, 9, 9, 9, 9, 9]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491055;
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
