function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let rows: Int32Array = new Int32Array(4);
    for (let block: number = 0; (block < n); (block = ((block + 4) | 0))) {
        for (let row: number = 0; (row < 4); (row = ((row + 1) | 0))) {
            (rows[row] = ((((block + row) | 0) < n) ? ((x[((block + row) | 0)] & 15) | 0) : 0));
        }
        for (let y: number = 0; (y < 4); (y = ((y + 1) | 0))) {
            for (let col: number = 0; (col < 4); (col = ((col + 1) | 0))) {
                if (((((rows[y] & (((1 << col) | 0))) | 0)) === 0)) {
                    continue;
                }
                let width: number = 1;
                while (((((col + width) | 0) < 4) && ((((rows[y] & (((1 << (((col + width) | 0))) | 0))) | 0)) !== 0))) {
                    (width = ((width + 1) | 0));
                }
                let mask: number = ((((((((1 << width) | 0)) - 1) | 0)) << col) | 0);
                let height: number = 1;
                while (((((y + height) | 0) < 4) && ((((rows[((y + height) | 0)] & mask) | 0)) === mask))) {
                    (height = ((height + 1) | 0));
                }
                for (let row: number = y; (row < ((y + height) | 0)); (row = ((row + 1) | 0))) {
                    (rows[row] = ((rows[row] & ((~mask) | 0)) | 0));
                }
                (hash = Mix(Mix(Mix(Mix(hash, y), col), width), height));
            }
        }
        (hash = Mix(hash, ((-1) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([0, 15, 15, 15, 15, 15, 7, 7, 0, 7, 14, 7, 0, 9, 9, 0, 9]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491012;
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
