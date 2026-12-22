function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 4) | 0) < n); (i = ((i + 5) | 0))) {
        let source: number = (Math.abs(x[i]) | 0);
        let kernel: number = ((1 + (((x[((i + 1) | 0)] & 7) | 0))) | 0);
        let stride: number = ((1 + (((x[((i + 2) | 0)] & 3) | 0))) | 0);
        let dilation: number = ((1 + (((x[((i + 3) | 0)] & 3) | 0))) | 0);
        let left: number = ((x[((i + 4) | 0)] & 3) | 0);
        let right: number = (((((x[((i + 4) | 0)] >> 2) | 0)) & 3) | 0);
        let effective: number = ((1 + (Math.imul((((kernel - 1) | 0)), dilation) | 0)) | 0);
        let free: number = ((((((source + left) | 0) + right) | 0) - effective) | 0);
        (hash = Mix(Mix(hash, ((free < 0) ? 0 : ((1 + ((free / stride) | 0)) | 0))), effective));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 5, 5, 5, 5]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 0, 3, 2, 1, 1, 2, 9, 2, 0, 3, 4, 12, 1, 3, 0, 11, 1, 7, 3, 3, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490620;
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
