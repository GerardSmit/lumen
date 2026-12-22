function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let cells: Int32Array = new Int32Array(9);
    for (let i: number = 0; (i < n); (i = ((i + 9) | 0))) {
        for (let j: number = 0; (j < 9); (j = ((j + 1) | 0))) {
            (cells[j] = ((((i + j) | 0) < n) ? (Math.abs(x[((i + j) | 0)]) | 0) : 0));
        }
        let changed: number = 0;
        do {
            (changed = 0);
            for (let j: number = 0; (j < 9); (j = ((j + 1) | 0))) {
                let amount: number = ((cells[j] / 4) | 0);
                if ((amount === 0)) {
                    continue;
                }
                (cells[j] = ((cells[j] - (Math.imul(4, amount) | 0)) | 0));
                if ((((j % 3) | 0) !== 0)) {
                    (cells[((j - 1) | 0)] = ((cells[((j - 1) | 0)] + amount) | 0));
                }
                if ((((j % 3) | 0) !== 2)) {
                    (cells[((j + 1) | 0)] = ((cells[((j + 1) | 0)] + amount) | 0));
                }
                if ((j >= 3)) {
                    (cells[((j - 3) | 0)] = ((cells[((j - 3) | 0)] + amount) | 0));
                }
                if ((j < 6)) {
                    (cells[((j + 3) | 0)] = ((cells[((j + 3) | 0)] + amount) | 0));
                }
                (changed = 1);
            }
        }
        while ((changed !== 0));
        for (let j: number = 0; (j < 9); (j = ((j + 1) | 0))) {
            (hash = Mix(hash, cells[j]));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 9, 1, 9, 9]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 20, 0, 0, 0, 0, 4, 0, 0, 0, 0, 3, 0, 0, 0, 0, 11, 11, 11, 11, 11, 11, 11, 11, 11]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489718;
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
