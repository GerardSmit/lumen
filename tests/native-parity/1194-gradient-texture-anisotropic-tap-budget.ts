function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let horizontal: number = (((Math.abs(x[i]) | 0) + (Math.abs(x[((i + 1) | 0)]) | 0)) | 0);
        let vertical: number = (((Math.abs(x[((i + 2) | 0)]) | 0) + (Math.abs(x[((i + 3) | 0)]) | 0)) | 0);
        let minor: number = (Math.max(1, (Math.min(horizontal, vertical) | 0)) | 0);
        let major: number = (Math.max(horizontal, vertical) | 0);
        let taps: number = Math.min(Math.max((((((((major + minor) | 0) - 1) | 0)) / minor) | 0), 1), 8);
        let level: number = 0;
        while ((minor >= 2)) {
            (minor = ((minor / 2) | 0));
            (level = ((level + 1) | 0));
        }
        (hash = Mix(Mix(Mix(hash, ((horizontal >= vertical) ? 0 : 1)), taps), level));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 5, 0, 2, 0, 2, 0, ((-6) | 0), 1, 9, 0, 0, 0, 4, 4, 2, 6]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490395;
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
