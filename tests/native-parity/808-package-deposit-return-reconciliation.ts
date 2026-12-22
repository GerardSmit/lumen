function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let outstanding: Int32Array = new Int32Array(4);
    outstanding.fill(0);
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let type: number = ((x[i] & 3) | 0);
        let signedUnits: number = x[((i + 1) | 0)];
        let actual: number = (Math.max(signedUnits, ((-outstanding[type]) | 0)) | 0);
        (outstanding[type] = ((outstanding[type] + actual) | 0));
        let cents: number = (Math.imul(actual, (((5 + (Math.imul(2, type) | 0)) | 0))) | 0);
        (hash = Mix(Mix(Mix(hash, cents), ((signedUnits - actual) | 0)), outstanding[type]));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 8, 10]);
    let values: Int32Array = new Int32Array([0, ((-6) | 0), 1, 6, 0, ((-1) | 0), 1, ((-7) | 0), 2, 4, 2, ((-2) | 0), 3, 8, 3, ((-8) | 0), 2, ((-3) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489753;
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
