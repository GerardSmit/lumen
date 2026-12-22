function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let row: number = ((x[i] & 15) | 0);
        let col: number = ((x[((i + 1) | 0)] & 15) | 0);
        let box: number = ((x[((i + 2) | 0)] & 15) | 0);
        let digitCode: number = (((Math.abs(x[((i + 3) | 0)]) | 0) % 5) | 0);
        let free: number = ((15 & ((~(((((row | col) | 0) | box) | 0))) | 0)) | 0);
        let conflict: number = (((digitCode !== 0) && ((((free & (((1 << (((digitCode - 1) | 0))) | 0))) | 0)) === 0)) ? 1 : 0);
        (hash = Mix(Mix(hash, ((digitCode === 0) ? free : 0)), conflict));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([1, 2, 4, 0, 0, 0, 8, 4, 0, 0, 0, 4, 15, 15, 15, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490384;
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
