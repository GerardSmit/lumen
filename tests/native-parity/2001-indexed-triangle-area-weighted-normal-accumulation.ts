function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let points: Int32Array = new Int32Array(12);
    let normal: Int32Array = new Int32Array(12);
    for (let block: number = 0; (block < n); (block = ((block + 18) | 0))) {
        let end: number = (Math.min(((block + 18) | 0), n) | 0);
        for (let v: number = 0; (v < 12); (v = ((v + 1) | 0))) {
            (points[v] = ((((block + v) | 0) < end) ? x[((block + v) | 0)] : 0));
            (normal[v] = 0);
        }
        let used: number = 0;
        for (let i: number = ((block + 12) | 0); (((i + 2) | 0) < end); (i = ((i + 3) | 0))) {
            let a: number = (Math.imul(3, (((x[i] & 3) | 0))) | 0);
            let b: number = (Math.imul(3, (((x[((i + 1) | 0)] & 3) | 0))) | 0);
            let c: number = (Math.imul(3, (((x[((i + 2) | 0)] & 3) | 0))) | 0);
            let ax: number = ((points[b] - points[a]) | 0);
            let ay: number = ((points[((b + 1) | 0)] - points[((a + 1) | 0)]) | 0);
            let az: number = ((points[((b + 2) | 0)] - points[((a + 2) | 0)]) | 0);
            let bx: number = ((points[c] - points[a]) | 0);
            let by: number = ((points[((c + 1) | 0)] - points[((a + 1) | 0)]) | 0);
            let bz: number = ((points[((c + 2) | 0)] - points[((a + 2) | 0)]) | 0);
            let nx: number = (((Math.imul(ay, bz) | 0) - (Math.imul(az, by) | 0)) | 0);
            let ny: number = (((Math.imul(az, bx) | 0) - (Math.imul(ax, bz) | 0)) | 0);
            let nz: number = (((Math.imul(ax, by) | 0) - (Math.imul(ay, bx) | 0)) | 0);
            if (((((((nx | ny) | 0) | nz) | 0)) === 0)) {
                continue;
            }
            (normal[a] = ((normal[a] + nx) | 0));
            (normal[((a + 1) | 0)] = ((normal[((a + 1) | 0)] + ny) | 0));
            (normal[((a + 2) | 0)] = ((normal[((a + 2) | 0)] + nz) | 0));
            (normal[b] = ((normal[b] + nx) | 0));
            (normal[((b + 1) | 0)] = ((normal[((b + 1) | 0)] + ny) | 0));
            (normal[((b + 2) | 0)] = ((normal[((b + 2) | 0)] + nz) | 0));
            (normal[c] = ((normal[c] + nx) | 0));
            (normal[((c + 1) | 0)] = ((normal[((c + 1) | 0)] + ny) | 0));
            (normal[((c + 2) | 0)] = ((normal[((c + 2) | 0)] + nz) | 0));
            (used = ((used + 1) | 0));
        }
        for (let v: number = 0; (v < 12); (v = ((v + 1) | 0))) {
            (hash = Mix(hash, normal[v]));
        }
        (hash = Mix(hash, used));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 18, 18, 18]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 3, 0, 0, 0, 0, 4, 1, 3, 1, 0, 1, 2, 3, 1, 0, 1, 1, 1, 9, 1, 1, 5, 1, 1, 1, 20, 1, 0, 1, 2, 1, 3, 1, 0, 0, 0, 0, 4, 0, 4, 4, 0, 4, 0, 0, 0, 1, 2, 0, 3, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490592;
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
