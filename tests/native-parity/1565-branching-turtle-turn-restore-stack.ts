function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let history: Int32Array = new Int32Array(24);
    let column: number = 0;
    let row: number = 0;
    let orientation: number = 0;
    let depth: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let op: number = ((x[i] & 7) | 0);
        if (((op === 0) || (op === 1))) {
            let step: number = ((op + 1) | 0);
            (column = ((column + ((orientation === 0) ? step : ((orientation === 2) ? ((-step) | 0) : 0))) | 0));
            (row = ((row + ((orientation === 1) ? step : ((orientation === 3) ? ((-step) | 0) : 0))) | 0));
        }
        else {
            if ((op === 2)) {
                (orientation = (((((orientation + 1) | 0)) & 3) | 0));
            }
            else {
                if ((op === 3)) {
                    (orientation = (((((orientation + 3) | 0)) & 3) | 0));
                }
                else {
                    if (((op === 4) && (depth < 8))) {
                        (history[(Math.imul(3, depth) | 0)] = column);
                        (history[(((Math.imul(3, depth) | 0) + 1) | 0)] = row);
                        (history[(((Math.imul(3, depth) | 0) + 2) | 0)] = orientation);
                        (depth = ((depth + 1) | 0));
                    }
                    else {
                        if (((op === 5) && (depth > 0))) {
                            (depth = ((depth - 1) | 0));
                            (column = history[(Math.imul(3, depth) | 0)]);
                            (row = history[(((Math.imul(3, depth) | 0) + 1) | 0)]);
                            (orientation = history[(((Math.imul(3, depth) | 0) + 2) | 0)]);
                        }
                    }
                }
            }
        }
        (hash = Mix(Mix(Mix(Mix(hash, column), row), orientation), depth));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 10, 6, 12]);
    let values: Int32Array = new Int32Array([4, 0, 2, 4, 1, 3, 5, 1, 5, 0, 5, 4, 2, 2, 5, 5, 4, 4, 4, 4, 4, 4, 4, 4, 4, 0, 5, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491052;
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
