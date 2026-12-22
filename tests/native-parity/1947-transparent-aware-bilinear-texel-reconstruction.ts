function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 9) | 0) < n); (i = ((i + 10) | 0))) {
        let u: number = ((x[i] & 7) | 0);
        let v: number = ((x[((i + 1) | 0)] & 7) | 0);
        let covered: number = 0;
        let color: number = 0;
        for (let j: number = 0; (j < 4); (j = ((j + 1) | 0))) {
            let baseWeight: number = (Math.imul(((((((j & 1) | 0)) !== 0) ? u : ((8 - u) | 0))), (((j >= 2) ? v : ((8 - v) | 0)))) | 0);
            let alpha: number = Math.min(Math.max(x[((((i + 6) | 0) + j) | 0)], 0), 8);
            (covered = ((covered + (Math.imul(baseWeight, alpha) | 0)) | 0));
            (color = ((color + (Math.imul((Math.imul(baseWeight, alpha) | 0), x[((((i + 2) | 0) + j) | 0)]) | 0)) | 0));
        }
        (hash = Mix(Mix(hash, ((covered === 0) ? 0 : ((color / covered) | 0))), covered));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 10, 10, 10]);
    let values: Int32Array = new Int32Array([4, 4, 0, 64, ((-64) | 0), 10, 8, 0, 0, 8, 0, 0, 9, 6, 4, 2, 0, 0, 0, 0, 4, 4, ((-5) | 0), 9, 11, ((-7) | 0), 8, 7, 5, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490666;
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
