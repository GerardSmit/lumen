function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 7) | 0) < n); (i = ((i + 8) | 0))) {
        let sumAlpha: number = 0;
        let premultiplied: number = 0;
        for (let sample: number = 0; (sample < 4); (sample = ((sample + 1) | 0))) {
            let alpha: number = Math.min(Math.max(x[((((i + (Math.imul(sample, 2) | 0)) | 0) + 1) | 0)], 0), 16);
            (sumAlpha = ((sumAlpha + alpha) | 0));
            (premultiplied = ((premultiplied + (Math.imul(alpha, x[((i + (Math.imul(sample, 2) | 0)) | 0)]) | 0)) | 0));
        }
        let color: number = ((sumAlpha === 0) ? 0 : ((premultiplied / sumAlpha) | 0));
        (hash = Mix(Mix(hash, color), ((sumAlpha / 4) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 8, 8, 8]);
    let values: Int32Array = new Int32Array([19, 0, ((-41) | 0), 16, 60, 0, 1, ((-1) | 0), 1, ((-1) | 0), 4, 0, ((-5) | 0), 0, 9, 0, 23, 4, 44, 4, ((-42) | 0), 10, 18, 8]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489758;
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
