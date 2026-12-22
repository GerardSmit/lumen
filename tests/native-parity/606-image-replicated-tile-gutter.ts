function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let height: number = ((n / 5) | 0);
    if ((height === 0)) {
        return hash;
    }
    for (let row: number = ((-1) | 0); (row <= height); (row = ((row + 1) | 0))) {
        for (let col: number = ((-1) | 0); (col <= 5); (col = ((col + 1) | 0))) {
            (hash = Mix(hash, x[(((Math.imul(5, Math.min(Math.max(row, 0), ((height - 1) | 0))) | 0) + Math.min(Math.max(col, 0), 4)) | 0)]));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 5, 10]);
    let values: Int32Array = new Int32Array([1, 2, 3, ((-1) | 0), 0, 5, 3, 8, 1, 2, 3, 4, 5, 7, 6, 5, 4, 3]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489967;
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
