function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 4) | 0) < n); (i = ((i + 5) | 0))) {
        let from: number = (Math.min(x[i], x[((i + 1) | 0)]) | 0);
        let to: number = (Math.max(x[i], x[((i + 1) | 0)]) | 0);
        let seam: number = Math.min(Math.max(x[((i + 2) | 0)], from), to);
        let before: number = ((1 + (((x[((i + 3) | 0)] & 7) | 0))) | 0);
        let after: number = ((1 + (((x[((i + 4) | 0)] & 7) | 0))) | 0);
        let numerator: number = (((Math.imul((((seam - from) | 0)), before) | 0) + (Math.imul((((to - seam) | 0)), after) | 0)) | 0);
        if ((x[i] > x[((i + 1) | 0)])) {
            (numerator = ((-numerator) | 0));
        }
        (hash = Mix(Mix(hash, ((numerator / 3) | 0)), ((numerator % 3) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 5, 5, 5]);
    let values: Int32Array = new Int32Array([0, 6, 3, 2, 5, 6, ((-1) | 0), 2, 1, 4, 0, 0, 2, 1, 1, ((-4) | 0), ((-3) | 0), 8, 0, 7]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491061;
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
