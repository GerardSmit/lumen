function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let ax: number = ((x[i] & 63) | 0);
        let ay: number = ((x[((i + 1) | 0)] & 63) | 0);
        let bx: number = ((x[((i + 2) | 0)] & 63) | 0);
        let by: number = ((x[((i + 3) | 0)] & 63) | 0);
        let level: number = 6;
        while (((ax !== bx) || (ay !== by))) {
            (ax = ((ax >> 1) | 0));
            (ay = ((ay >> 1) | 0));
            (bx = ((bx >> 1) | 0));
            (by = ((by >> 1) | 0));
            (level = ((level - 1) | 0));
        }
        (hash = Mix(Mix(Mix(hash, level), ax), ay));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 1, 1, 1, 2, 63, 0, 0, 0, ((-1) | 0), ((-1) | 0), ((-2) | 0), ((-2) | 0), 40, 50, 42, 49]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490420;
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
