function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let q: Int32Array = new Int32Array(4);
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let missing: number = ((x[i] & 3) | 0);
        let used: number = 0;
        let index: number = ((i + 1) | 0);
        for (let axis: number = 0; (axis < 4); (axis = ((axis + 1) | 0))) {
            (q[axis] = ((axis === missing) ? 0 : ((x[(index++)] % 12) | 0)));
            (used = ((used + (Math.imul(q[axis], q[axis]) | 0)) | 0));
        }
        if ((used > 256)) {
            (hash = Mix(hash, ((-999) | 0)));
            continue;
        }
        let residual: number = ((256 - used) | 0);
        let root: number = (Math.sqrt(residual) | 0);
        (q[missing] = root);
        for (let axis: number = 0; (axis < 4); (axis = ((axis + 1) | 0))) {
            (hash = Mix(hash, q[axis]));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 3, 3, 4, ((-5) | 0), 2, 11, 11, 11, 1, ((-7) | 0), ((-8) | 0), ((-9) | 0), 0, 3, ((-4) | 0), 11]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490668;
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
