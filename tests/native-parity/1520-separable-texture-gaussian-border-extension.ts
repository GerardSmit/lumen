function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let rows: number = ((n / 5) | 0);
    let horizontal: Int32Array = new Int32Array(145);
    for (let row: number = 0; (row < rows); (row = ((row + 1) | 0))) {
        for (let col: number = 0; (col < 5); (col = ((col + 1) | 0))) {
            let position: number = (((Math.imul(5, row) | 0) + col) | 0);
            (horizontal[position] = ((((x[(((Math.imul(5, row) | 0) + (Math.max(0, ((col - 1) | 0)) | 0)) | 0)] + (Math.imul(2, x[position]) | 0)) | 0) + x[(((Math.imul(5, row) | 0) + (Math.min(4, ((col + 1) | 0)) | 0)) | 0)]) | 0));
        }
    }
    for (let row: number = 0; (row < rows); (row = ((row + 1) | 0))) {
        for (let col: number = 0; (col < 5); (col = ((col + 1) | 0))) {
            let position: number = (((Math.imul(5, row) | 0) + col) | 0);
            let above: number = horizontal[(((Math.imul(5, (Math.max(0, ((row - 1) | 0)) | 0)) | 0) + col) | 0)];
            let below: number = horizontal[(((Math.imul(5, (Math.min(((rows - 1) | 0), ((row + 1) | 0)) | 0)) | 0) + col) | 0)];
            let result: number = (((((((above + (Math.imul(2, horizontal[position]) | 0)) | 0) + below) | 0)) / 16) | 0);
            (hash = Mix(hash, result));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 10, 10]);
    let values: Int32Array = new Int32Array([0, 0, 20, 0, 0, 1, 2, 3, 4, 5, 9, 10, 11, 12, 13, ((-64) | 0), 0, 0, 0, 64, 28, 12, ((-4) | 0), 4, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490049;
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
