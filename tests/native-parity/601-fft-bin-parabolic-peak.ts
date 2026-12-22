function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 1; (((i + 1) | 0) < n); (i = ((i + 1) | 0))) {
        let left: number = (Math.abs(x[((i - 1) | 0)]) | 0);
        let center: number = (Math.abs(x[i]) | 0);
        let right: number = (Math.abs(x[((i + 1) | 0)]) | 0);
        if (((center <= left) || (center <= right))) {
            continue;
        }
        let denominator: number = (Math.imul(2, ((((((Math.imul(2, center) | 0) - left) | 0) - right) | 0))) | 0);
        let position: number = (((Math.imul(1024, i) | 0) + (((Math.imul(1024, (((right - left) | 0))) | 0) / denominator) | 0)) | 0);
        (hash = Mix(hash, position));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 2]);
    let values: Int32Array = new Int32Array([3, 7, 5, 5, 7, 3, ((-2) | 0), ((-4) | 0), ((-2) | 0), 5, 5, 0, 0, 8]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489960;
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
