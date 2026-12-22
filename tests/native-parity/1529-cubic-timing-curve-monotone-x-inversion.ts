function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 4) | 0) < n); (i = ((i + 5) | 0))) {
        let x0: number = (Math.min((Math.abs(x[i]) | 0), (Math.abs(x[((i + 1) | 0)]) | 0)) | 0);
        let x1: number = (Math.max((Math.abs(x[i]) | 0), (Math.abs(x[((i + 1) | 0)]) | 0)) | 0);
        let y0: number = x[((i + 2) | 0)];
        let y1: number = x[((i + 3) | 0)];
        let wanted: number = (Math.imul((Math.abs(x[((i + 4) | 0)]) | 0), 262144) | 0);
        let lower: number = 0;
        let upper: number = 64;
        while ((lower < upper)) {
            let mid: number = (((((lower + upper) | 0)) / 2) | 0);
            let t: number = ((64 - mid) | 0);
            let progress: number = (((((Math.imul((Math.imul((Math.imul((Math.imul(3, t) | 0), t) | 0), mid) | 0), x0) | 0) + (Math.imul((Math.imul((Math.imul((Math.imul(3, t) | 0), mid) | 0), mid) | 0), x1) | 0)) | 0) + (Math.imul((Math.imul((Math.imul(mid, mid) | 0), mid) | 0), 64) | 0)) | 0);
            if ((progress >= wanted)) {
                (upper = mid);
            }
            else {
                (lower = ((mid + 1) | 0));
            }
        }
        let rest: number = ((64 - lower) | 0);
        let y: number = ((((((((Math.imul((Math.imul((Math.imul((Math.imul(3, rest) | 0), rest) | 0), lower) | 0), y0) | 0) + (Math.imul((Math.imul((Math.imul((Math.imul(3, rest) | 0), lower) | 0), lower) | 0), y1) | 0)) | 0) + (Math.imul((Math.imul((Math.imul(lower, lower) | 0), lower) | 0), 64) | 0)) | 0)) / 262144) | 0);
        (hash = Mix(Mix(hash, lower), y));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 5, 5, 5]);
    let values: Int32Array = new Int32Array([0, 64, ((-32) | 0), 45, 0, 0, 64, ((-32) | 0), 45, 64, 18, 46, 16, 48, 32, 44, 17, 50, ((-40) | 0), 32]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490056;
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
