function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (block < n); (block = ((block + 7) | 0))) {
        let first: number = 0;
        let second: number = 0;
        let third: number = 0;
        for (let i: number = block, end: number = (Math.min(((block + 7) | 0), n) | 0); (i < end); (i = ((i + 1) | 0))) {
            (third = ((third + (Math.imul(second, x[i]) | 0)) | 0));
            (second = ((second + (Math.imul(first, x[i]) | 0)) | 0));
            (first = ((first + x[i]) | 0));
        }
        (hash = Mix(Mix(Mix(hash, first), second), third));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 3, 3, 8]);
    let values: Int32Array = new Int32Array([((-3) | 0), 9, ((-3) | 0), 2, 7, ((-9) | 0), ((-9) | 0), ((-9) | 0), 0, 9, 0, 0, 12, 0, 0, 6]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491057;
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
