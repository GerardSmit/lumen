function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let low: number = (((((x[i] + 64) | 0)) & 127) | 0);
        let high: number = (((((x[((i + 1) | 0)] + 64) | 0)) & 127) | 0);
        let bend: number = (((((low | (((high << 7) | 0))) | 0)) - 8192) | 0);
        let span: number = (Math.imul(100, (((1 + (((x[((i + 2) | 0)] & 15) | 0))) | 0))) | 0);
        let offset: number = (((Math.imul(bend, span) | 0) / (((bend < 0) ? 8192 : 8191))) | 0);
        (hash = Mix(Mix(hash, bend), offset));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([((-64) | 0), ((-64) | 0), 3, ((-64) | 0), 0, 3, 63, 63, 3, ((-63) | 0), 0, 15, 0, ((-1) | 0), 8]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490426;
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
