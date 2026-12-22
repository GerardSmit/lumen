function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let a: number = x[i];
        let b: number = x[((i + 1) | 0)];
        let c: number = ((((-a) | 0) - b) | 0);
        let p: number = ((a >= 0) ? (((((a + 2) | 0)) / 4) | 0) : ((-((((((((-a) | 0) + 2) | 0)) / 4) | 0))) | 0));
        let q: number = ((b >= 0) ? (((((b + 2) | 0)) / 4) | 0) : ((-((((((((-b) | 0) + 2) | 0)) / 4) | 0))) | 0));
        let r: number = ((c >= 0) ? (((((c + 2) | 0)) / 4) | 0) : ((-((((((((-c) | 0) + 2) | 0)) / 4) | 0))) | 0));
        let e0: number = (Math.abs((((Math.imul(4, p) | 0) - a) | 0)) | 0);
        let e1: number = (Math.abs((((Math.imul(4, q) | 0) - b) | 0)) | 0);
        let e2: number = (Math.abs((((Math.imul(4, r) | 0) - c) | 0)) | 0);
        if (((e0 >= e1) && (e0 >= e2))) {
            (p = ((((-q) | 0) - r) | 0));
        }
        else {
            if ((e1 >= e2)) {
                (q = ((((-p) | 0) - r) | 0));
            }
            else {
                (r = ((((-p) | 0) - q) | 0));
            }
        }
        (hash = Mix(Mix(Mix(hash, p), q), r));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 2, 2, 2]);
    let values: Int32Array = new Int32Array([0, 0, 2, 2, 2, ((-1) | 0), ((-1) | 0), 2, ((-2) | 0), ((-2) | 0), ((-4) | 0), 4, 32, ((-64) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491043;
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
