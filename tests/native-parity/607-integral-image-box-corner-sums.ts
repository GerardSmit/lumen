function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let height: number = ((n / 5) | 0);
    let table: Int32Array = new Int32Array(180);
    table.fill(0);
    for (let y: number = 0; (y < height); (y = ((y + 1) | 0))) {
        let rowSum: number = 0;
        for (let col: number = 0; (col < 5); (col = ((col + 1) | 0))) {
            (rowSum = ((rowSum + x[(((Math.imul(y, 5) | 0) + col) | 0)]) | 0));
            (table[(((((Math.imul((((y + 1) | 0)), 6) | 0) + col) | 0) + 1) | 0)] = ((table[(((((Math.imul(y, 6) | 0) + col) | 0) + 1) | 0)] + rowSum) | 0));
        }
    }
    for (let bottom: number = 1; (bottom <= height); (bottom = ((bottom + 1) | 0))) {
        for (let right: number = 1; (right <= 5); (right = ((right + 1) | 0))) {
            let top: number = (Math.max(0, ((bottom - 3) | 0)) | 0);
            let left: number = (Math.max(0, ((right - 2) | 0)) | 0);
            let sum: number = ((((((table[(((Math.imul(bottom, 6) | 0) + right) | 0)] - table[(((Math.imul(top, 6) | 0) + right) | 0)]) | 0) - table[(((Math.imul(bottom, 6) | 0) + left) | 0)]) | 0) + table[(((Math.imul(top, 6) | 0) + left) | 0)]) | 0);
            (hash = Mix(hash, sum));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 20, 30]);
    let values: Int32Array = new Int32Array([1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, ((-9) | 0), ((-8) | 0), ((-7) | 0), ((-6) | 0), ((-5) | 0), ((-4) | 0), ((-3) | 0), ((-2) | 0), ((-1) | 0), 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489966;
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
