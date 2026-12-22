function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let table: Int32Array = new Int32Array(8);
    for (let block: number = 0; (((block + 1) | 0) < n); (block = ((block + 8) | 0))) {
        let end: number = (Math.min(((block + 8) | 0), n) | 0);
        let low: number = 9;
        let high: number = 0;
        for (let i: number = block; (((i + 1) | 0) < end); (i = ((i + 2) | 0))) {
            let key: number = ((x[i] & 7) | 0);
            (low = (Math.min(low, key) | 0));
            (high = (Math.max(high, key) | 0));
        }
        for (let key: number = low; (key <= high); (key = ((key + 1) | 0))) {
            (table[key] = ((-999) | 0));
        }
        for (let i: number = block; (((i + 1) | 0) < end); (i = ((i + 2) | 0))) {
            (table[((x[i] & 7) | 0)] = x[((i + 1) | 0)]);
        }
        (hash = Mix(Mix(hash, low), ((((high - low) | 0) + 1) | 0)));
        for (let key: number = low; (key <= high); (key = ((key + 1) | 0))) {
            (hash = Mix(hash, table[key]));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 2, 8, 4, 8]);
    let values: Int32Array = new Int32Array([0, 1, 2, 5, 4, 3, 7, 3, 9, 0, 18, 0, 0, 7, 7, 1, 1, 7, 2, 1, 3, 6, 4]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491068;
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
