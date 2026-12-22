function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let vw: number = (((Math.abs(x[i]) | 0) + 1) | 0);
        let vh: number = (((Math.abs(x[((i + 1) | 0)]) | 0) + 1) | 0);
        let cw: number = (((Math.abs(x[((i + 2) | 0)]) | 0) + 1) | 0);
        let ch: number = (((Math.abs(x[((i + 3) | 0)]) | 0) + 1) | 0);
        let width: number = vw;
        let height: number = vh;
        if (((Math.imul(vw, ch) | 0) <= (Math.imul(vh, cw) | 0))) {
            (height = (Math.max(1, (((Math.imul(vw, ch) | 0) / cw) | 0)) | 0));
        }
        else {
            (width = (Math.max(1, (((Math.imul(vh, cw) | 0) / ch) | 0)) | 0));
        }
        (hash = Mix(Mix(Mix(Mix(hash, (((((vw - width) | 0)) / 2) | 0)), (((((vh - height) | 0)) / 2) | 0)), width), height));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([4, 3, 7, 3, 4, 3, 0, 8, 0, 0, 5, 7, 20, 12, 16, 8, 5, 5, 1, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490394;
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
