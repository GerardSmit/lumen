function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let weight: Int32Array = new Int32Array(4);
    for (let i: number = 0; (((i + 4) | 0) < n); (i = ((i + 5) | 0))) {
        let mask: number = ((x[i] & 15) | 0);
        let top: number = ((-999) | 0);
        for (let j: number = 0; (j < 4); (j = ((j + 1) | 0))) {
            if (((((mask & (((1 << j) | 0))) | 0)) !== 0)) {
                (top = (Math.max(top, x[((((i + 1) | 0) + j) | 0)]) | 0));
            }
        }
        let sum: number = 0;
        for (let j: number = 0; (j < 4); (j = ((j + 1) | 0))) {
            let relative: number = (Math.min(8, ((top - x[((((i + 1) | 0) + j) | 0)]) | 0)) | 0);
            (weight[j] = (((((mask & (((1 << j) | 0))) | 0)) === 0) ? 0 : ((256 >> relative) | 0)));
            (sum = ((sum + weight[j]) | 0));
        }
        for (let j: number = 0; (j < 4); (j = ((j + 1) | 0))) {
            (hash = Mix(hash, ((sum > 0) ? (((Math.imul(1024, weight[j]) | 0) / sum) | 0) : 0)));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 5, 5, 5, 5]);
    let values: Int32Array = new Int32Array([0, 5, 4, 3, 2, 14, 64, 5, 4, 3, 15, 5, 5, 5, 5, 1, ((-64) | 0), 64, 64, 64, 5, ((-32) | 0), 7, ((-34) | 0), 18]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490619;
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
