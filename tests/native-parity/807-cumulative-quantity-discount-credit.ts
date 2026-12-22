function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let previous: number = 0;
    let quantity: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        (quantity = (Math.max(0, ((quantity + x[i]) | 0)) | 0));
        let unit: number = ((quantity >= 20) ? 7 : ((quantity >= 7) ? 8 : 10));
        let total: number = (Math.imul(unit, quantity) | 0);
        (hash = Mix(Mix(hash, quantity), ((total - previous) | 0)));
        (previous = total);
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 10, 2, 3]);
    let values: Int32Array = new Int32Array([6, 1, 12, 1, 1, ((-1) | 0), ((-1) | 0), ((-13) | 0), ((-1) | 0), ((-8) | 0), 64, ((-64) | 0), ((-10) | 0), 2, ((-1) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489750;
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
