function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let reference: number = (Math.imul(7, x[i]) | 0);
        let suffix: number = ((x[((i + 1) | 0)] & 63) | 0);
        let difference: number = ((reference - suffix) | 0);
        let era: number = ((difference >= 0) ? ((difference / 64) | 0) : ((-((((((((-difference) | 0) + 63) | 0)) / 64) | 0))) | 0));
        let earlier: number = (((Math.imul(era, 64) | 0) + suffix) | 0);
        let later: number = ((earlier + 64) | 0);
        let restored: number = ((((reference - earlier) | 0) <= ((later - reference) | 0)) ? earlier : later);
        (hash = Mix(Mix(hash, restored), ((restored - reference) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 2, 2, 2]);
    let values: Int32Array = new Int32Array([0, 32, 8, 24, ((-8) | 0), 40, 1, 8, ((-1) | 0), 62, 64, 0, ((-64) | 0), 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490671;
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
