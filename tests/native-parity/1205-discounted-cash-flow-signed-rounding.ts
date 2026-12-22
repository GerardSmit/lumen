function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let factor: number = 10000;
    let total: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let contribution: number = (((Math.imul(x[i], factor) | 0) / 10000) | 0);
        (total = ((total + contribution) | 0));
        (hash = Mix(Mix(hash, contribution), total));
        (factor = (((Math.imul(factor, 19) | 0) / 20) | 0));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 3]);
    let values: Int32Array = new Int32Array([25, ((-25) | 0), 25, ((-25) | 0), 0, 0, 60, ((-60) | 0), 1, 1, ((-1) | 0), ((-1) | 0), 64, 64, 64]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490372;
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
