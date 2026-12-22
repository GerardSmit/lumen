function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let seen: Int32Array = new Int32Array(8);
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let side: number = ((1 << (((x[i] & 3) | 0))) | 0);
        let x0: number = ((x[((i + 1) | 0)] & (((side - 1) | 0))) | 0);
        let y0: number = ((x[((i + 2) | 0)] & (((side - 1) | 0))) | 0);
        let count: number = 0;
        for (let dy: number = ((-1) | 0); (dy <= 1); (dy = ((dy + 1) | 0))) {
            for (let dx: number = ((-1) | 0); (dx <= 1); (dx = ((dx + 1) | 0))) {
                let row: number = ((y0 + dy) | 0);
                let col: number = (((((x0 + dx) | 0)) & (((side - 1) | 0))) | 0);
                if ((((row < 0) || (row >= side)) || (((col === x0) && (row === y0))))) {
                    continue;
                }
                let id: number = (((Math.imul(row, side) | 0) + col) | 0);
                let exists: number = 0;
                for (let j: number = 0; (j < count); (j = ((j + 1) | 0))) {
                    if ((seen[j] === id)) {
                        (exists = 1);
                    }
                }
                if ((exists === 0)) {
                    (seen[(count++)] = id);
                    (hash = Mix(hash, id));
                }
            }
        }
        (hash = Mix(hash, count));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([1, 0, 0, 0, 0, 0, 2, 0, 0, 2, 0, 3, 2, 3, 2]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490670;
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
