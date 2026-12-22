function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let width: number = ((n / 2) | 0);
    let depth: Int32Array = new Int32Array(74);
    depth.fill(0);
    for (let i: number = 0; (i < width); (i = ((i + 1) | 0))) {
        let target: number = ((i + x[(((Math.imul(i, 2) | 0) + 1) | 0)]) | 0);
        let candidate: number = x[(Math.imul(i, 2) | 0)];
        if (((((target >= 0) && (target < width)) && (candidate > 0)) && (((depth[target] === 0) || (candidate < depth[target]))))) {
            (depth[target] = candidate);
        }
    }
    for (let i: number = 0; (i < width); (i = ((i + 1) | 0))) {
        (hash = Mix(hash, depth[i]));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 6, 6, 6]);
    let values: Int32Array = new Int32Array([12, 5, 1, 11, 0, 2, ((-1) | 0), ((-3) | 0), 0, 8, ((-9) | 0), 4, 0, 5, 0, 3, ((-1) | 0), 7, ((-2) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489937;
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
