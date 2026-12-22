function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let a: number = x[i];
        let b: number = x[((i + 1) | 0)];
        let c: number = x[((i + 2) | 0)];
        let ax: number = (Math.abs(a) | 0);
        let ay: number = (Math.abs(b) | 0);
        let az: number = (Math.abs(c) | 0);
        let major: number = (Math.max(ax, (Math.max(ay, az) | 0)) | 0);
        if ((major === 0)) {
            (hash = Mix(hash, ((-1) | 0)));
            continue;
        }
        let face: number = 0;
        let u: number = 0;
        let v: number = 0;
        if ((ax === major)) {
            (face = ((a > 0) ? 0 : 1));
            (u = ((a > 0) ? ((-c) | 0) : c));
            (v = ((-b) | 0));
        }
        else {
            if ((ay === major)) {
                (face = ((b > 0) ? 2 : 3));
                (u = a);
                (v = ((b > 0) ? c : ((-c) | 0)));
            }
            else {
                (face = ((c > 0) ? 4 : 5));
                (u = ((c > 0) ? a : ((-a) | 0)));
                (v = ((-b) | 0));
            }
        }
        (hash = Mix(Mix(Mix(hash, face), (((Math.imul(32, u) | 0) / major) | 0)), (((Math.imul(32, v) | 0) / major) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([0, 0, 0, 4, 2, 1, ((-4) | 0), 2, 1, 1, 4, 2, 1, ((-4) | 0), 2, 1, 2, 4, 1, 2, ((-4) | 0), 7, 7, ((-7) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490613;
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
