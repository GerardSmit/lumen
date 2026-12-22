function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let column: number = 0;
    let row: number = 0;
    let originColumn: number = 0;
    let originRow: number = 0;
    let open: number = 0;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let operation: number = ((x[i] & 3) | 0);
        if ((operation === 0)) {
            (column = ((column + x[((i + 1) | 0)]) | 0));
            (row = ((row + x[((i + 2) | 0)]) | 0));
            (originColumn = column);
            (originRow = row);
            (open = 1);
        }
        else {
            if (((operation === 1) && (open !== 0))) {
                (column = ((column + x[((i + 1) | 0)]) | 0));
                (row = ((row + x[((i + 2) | 0)]) | 0));
            }
            else {
                if (((operation === 2) && (open !== 0))) {
                    (hash = Mix(Mix(Mix(hash, operation), originColumn), originRow));
                    (open = 0);
                    continue;
                }
                else {
                    continue;
                }
            }
        }
        (hash = Mix(Mix(Mix(hash, operation), column), row));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 12, 12]);
    let values: Int32Array = new Int32Array([1, 2, 3, 0, 2, 3, 1, 4, 5, 2, 8, 9, 0, 0, 0, 0, 0, 0, 2, 0, 0, 2, 0, 0, 1, 1, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490425;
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
