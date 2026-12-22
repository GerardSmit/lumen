function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (block < n); (block = ((block + 4) | 0))) {
        let low: number = 0;
        let high: number = 0;
        let unknown: number = 0;
        for (let i: number = block, end: number = (Math.min(((block + 4) | 0), n) | 0); (i < end); (i = ((i + 1) | 0))) {
            let state: number = ((x[i] & 3) | 0);
            (low = ((low | ((state === 0) ? 1 : 0)) | 0));
            (high = ((high | ((state === 1) ? 1 : 0)) | 0));
            (unknown = ((unknown | ((state === 3) ? 1 : 0)) | 0));
        }
        let collision: number = ((low & high) | 0);
        let output: number = (((unknown !== 0) || (collision !== 0)) ? 3 : ((low !== 0) ? 0 : ((high !== 0) ? 1 : 2)));
        (hash = Mix(Mix(hash, output), collision));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 2, 2, 4, 4]);
    let values: Int32Array = new Int32Array([0, 1, 2, 2, 2, 2, 3, 2, 2, 0, 2, 2, 2, 1, 3, 2]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491038;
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
