function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let a: number = ((1 + ((((Math.abs(x[i]) | 0) & 3) | 0))) | 0);
        let b: number = ((1 + ((((Math.abs(x[((i + 1) | 0)]) | 0) & 3) | 0))) | 0);
        let c: number = ((1 + ((((Math.abs(x[((i + 2) | 0)]) | 0) & 3) | 0))) | 0);
        let period: number = ((((a + (Math.imul(2, b) | 0)) | 0) + c) | 0);
        let local: number = (((((((x[((i + 3) | 0)] % period) | 0) + period) | 0)) % period) | 0);
        let frame: number = ((local < a) ? 0 : ((local < ((a + b) | 0)) ? 1 : ((local < ((((a + b) | 0) + c) | 0)) ? 2 : 1)));
        let returning: number = ((local >= ((((a + b) | 0) + c) | 0)) ? 1 : 0);
        (hash = Mix(Mix(hash, frame), returning));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([0, 0, 0, ((-1) | 0), 0, 0, 0, 3, 2, 1, 1, 7, 3, 2, 1, ((-16) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490058;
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
