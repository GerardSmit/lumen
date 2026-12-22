function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let length: Int32Array = new Int32Array(3);
    let order: Int32Array = new Int32Array(3);
    for (let block: number = 0; (((block + 11) | 0) < n); (block = ((block + 12) | 0))) {
        for (let i: number = 0; (i < 3); (i = ((i + 1) | 0))) {
            (length[i] = ((x[((block + i) | 0)] & 3) | 0));
            (order[i] = i);
        }
        for (let i: number = 1; (i < 3); (i = ((i + 1) | 0))) {
            let row: number = order[i];
            let take: number = i;
            while (((take > 0) && (length[order[((take - 1) | 0)]] < length[row]))) {
                (order[take] = order[((take - 1) | 0)]);
                (take = ((take - 1) | 0));
            }
            (order[take] = row);
        }
        for (let i: number = 0; (i < 3); (i = ((i + 1) | 0))) {
            (hash = Mix(hash, order[i]));
        }
        for (let column: number = 0; (column < length[order[0]]); (column = ((column + 1) | 0))) {
            for (let lane: number = 0; (lane < 3); (lane = ((lane + 1) | 0))) {
                let row: number = order[lane];
                (hash = Mix(hash, ((column < length[row]) ? x[((((((block + 3) | 0) + (Math.imul(3, row) | 0)) | 0) + column) | 0)] : ((-999) | 0))));
            }
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 12, 12, 12]);
    let values: Int32Array = new Int32Array([2, 2, 1, 11, 12, 13, 21, 22, 23, 31, 32, 33, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 3, 2, 3, ((-21) | 0), 0, 5, 9, 8, 7, 13, 20, 45]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490593;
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
