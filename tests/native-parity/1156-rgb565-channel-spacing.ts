function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let red: number = Math.min(Math.max((Math.imul((((x[i] + 64) | 0)), 2) | 0), 0), 255);
        let green: number = Math.min(Math.max((Math.imul((((x[((i + 1) | 0)] + 64) | 0)), 2) | 0), 0), 255);
        let blue: number = Math.min(Math.max((Math.imul((((x[((i + 2) | 0)] + 64) | 0)), 2) | 0), 0), 255);
        let r5: number = ((((((Math.imul(31, red) | 0) + 127) | 0)) / 255) | 0);
        let g6: number = ((((((Math.imul(63, green) | 0) + 127) | 0)) / 255) | 0);
        let b5: number = ((((((Math.imul(31, blue) | 0) + 127) | 0)) / 255) | 0);
        let pixel: number = (((((((r5 << 11) | 0)) | (((g6 << 5) | 0))) | 0) | b5) | 0);
        (hash = Mix(hash, pixel));
        (hash = Mix(Mix(Mix(hash, (((((r5 << 3) | 0)) | (((r5 >> 2) | 0))) | 0)), (((((g6 << 2) | 0)) | (((g6 >> 4) | 0))) | 0)), (((((b5 << 3) | 0)) | (((b5 >> 2) | 0))) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([((-64) | 0), ((-64) | 0), ((-64) | 0), 64, 64, 64, 0, 0, 0, ((-60) | 0), ((-63) | 0), ((-60) | 0), ((-30) | 0), ((-14) | 0), 23]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490421;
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
