function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let units: number = (Math.abs(x[i]) | 0);
        let charge: number = (((((Math.imul(2, (Math.min(units, 10) | 0)) | 0) + (Math.imul(3, Math.min(Math.max(((units - 10) | 0), 0), 15)) | 0)) | 0) + (Math.imul(6, (Math.max(0, ((units - 25) | 0)) | 0)) | 0)) | 0);
        (hash = Mix(hash, ((x[i] < 0) ? ((-charge) | 0) : charge)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 13, 2]);
    let values: Int32Array = new Int32Array([0, 9, 10, 11, 24, 25, 26, ((-9) | 0), ((-10) | 0), ((-11) | 0), ((-24) | 0), ((-25) | 0), ((-26) | 0), 64, ((-64) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489745;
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
