function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let left: number = 1;
    let right: number = 1;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let command: number = ((x[i] & 7) | 0);
        if (((((command & 4) | 0)) !== 0)) {
            (left = (right = 1));
        }
        let a: number = ((command & 1) | 0);
        let b: number = (((((command >> 1) | 0)) & 1) | 0);
        let line: number = (((((left === 0) || (a !== 0))) && (((right === 0) || (b !== 0)))) ? 1 : 0);
        if ((((line === 0) && (left !== 0)) && (a !== 0))) {
            (left = 0);
        }
        if ((((line === 0) && (right !== 0)) && (b !== 0))) {
            (right = 0);
        }
        (hash = Mix(Mix(hash, line), ((left + (Math.imul(2, right) | 0)) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 6, 4]);
    let values: Int32Array = new Int32Array([2, 1, 2, 7, 1, 2, 0, 0, 3, 3, 4, 0, 7, 1, 3, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490651;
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
