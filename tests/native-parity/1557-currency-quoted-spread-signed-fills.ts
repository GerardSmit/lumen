function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let amount: number = x[i];
        let low: number = (((Math.min((Math.abs(x[((i + 1) | 0)]) | 0), (Math.abs(x[((i + 2) | 0)]) | 0)) | 0) + 1) | 0);
        let high: number = (((Math.max((Math.abs(x[((i + 1) | 0)]) | 0), (Math.abs(x[((i + 2) | 0)]) | 0)) | 0) + 1) | 0);
        let gross: number = (Math.imul(amount, (((amount < 0) ? high : low))) | 0);
        let settled: number = ((gross >= 0) ? ((gross / 7) | 0) : ((-((((((((-gross) | 0) + 6) | 0)) / 7) | 0))) | 0));
        (hash = Mix(Mix(hash, settled), ((gross - (Math.imul(7, settled) | 0)) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([20, 2, 4, ((-20) | 0), 2, 4, ((-1) | 0), 0, 1, 0, 9, 40, 1, 1, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491044;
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
