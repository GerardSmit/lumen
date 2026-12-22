function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let original: number = (Math.imul(x[i], 19) | 0);
        let level: number = (Math.abs(original) | 0);
        let shift: number = 0;
        while ((level >= 16)) {
            (level = ((level / 2) | 0));
            (shift = ((shift + 1) | 0));
        }
        let magnitude: number = (((((level << shift) | 0)) + (((shift === 0) ? 0 : ((1 << (((shift - 1) | 0))) | 0)))) | 0);
        let code: number = (((((((original < 0) ? 128 : 0)) | (((shift << 4) | 0))) | 0) | level) | 0);
        (hash = Mix(Mix(hash, code), ((original < 0) ? ((-magnitude) | 0) : magnitude)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 2, 6, 4]);
    let values: Int32Array = new Int32Array([0, 1, ((-1) | 0), 2, 4, 8, 16, 32, 64, 31, ((-31) | 0), 30, ((-32) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491058;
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
