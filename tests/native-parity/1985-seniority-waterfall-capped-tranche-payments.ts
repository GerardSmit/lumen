function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let amount: number = (Math.abs(x[i]) | 0);
        let first: number = (Math.abs(x[((i + 1) | 0)]) | 0);
        let second: number = (Math.abs(x[((i + 2) | 0)]) | 0);
        let third: number = (Math.abs(x[((i + 3) | 0)]) | 0);
        let senior: number = (Math.min(amount, first) | 0);
        let junior: number = (Math.min(((amount - senior) | 0), second) | 0);
        let residual: number = (Math.min(((((amount - senior) | 0) - junior) | 0), third) | 0);
        (hash = Mix(Mix(Mix(Mix(hash, ((first - senior) | 0)), ((second - junior) | 0)), ((third - residual) | 0)), ((((((amount - senior) | 0) - junior) | 0) - residual) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([10, 12, 8, 2, 60, 5, 6, 9, 0, 9, 7, 5, 12, 4, 8, 3]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490608;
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
