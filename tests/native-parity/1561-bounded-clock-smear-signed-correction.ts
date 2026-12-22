function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let tick: number = x[i];
        let start: number = x[((i + 1) | 0)];
        let width: number = (((Math.abs(x[((i + 2) | 0)]) | 0) + 1) | 0);
        let bias: number = Math.min(Math.max(x[((i + 3) | 0)], ((-12) | 0)), 12);
        let progress: number = Math.min(Math.max(((tick - start) | 0), 0), width);
        let correction: number = (((Math.imul(bias, progress) | 0) / width) | 0);
        (hash = Mix(Mix(hash, ((tick + correction) | 0)), correction));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([8, 0, 15, 12, 8, 0, 15, ((-12) | 0), ((-4) | 0), 3, 2, 12, 64, 3, 2, 12, 4, 4, 0, 8]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491048;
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
