function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 5) | 0) < n); (i = ((i + 6) | 0))) {
        let brightest: number = 1;
        for (let channel: number = 0; (channel < 3); (channel = ((channel + 1) | 0))) {
            (brightest = (Math.max(brightest, (Math.max(0, x[((i + channel) | 0)]) | 0)) | 0));
        }
        for (let channel: number = 0; (channel < 3); (channel = ((channel + 1) | 0))) {
            let reference: number = (Math.max(0, x[((i + channel) | 0)]) | 0);
            let sample: number = (Math.max(0, x[((((i + 3) | 0) + channel) | 0)]) | 0);
            let scaled: number = ((reference === 0) ? sample : (Math.min(127, ((((((Math.imul(sample, brightest) | 0) + ((reference / 2) | 0)) | 0)) / reference) | 0)) | 0));
            (hash = Mix(hash, scaled));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 6, 6, 6]);
    let values: Int32Array = new Int32Array([0, 1, 2, 10, 5, 2, 9, 9, 9, 24, 17, 0, ((-1) | 0), 0, 1, 9, 9, 9, 1, 64, 2, 64, 5, 64]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490053;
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
