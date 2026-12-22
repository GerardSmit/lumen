function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let board: Int32Array = new Int32Array(9);
    for (let block: number = 0; (((block + 9) | 0) < n); (block = ((block + 10) | 0))) {
        let move: number = (((Math.abs(x[((block + 9) | 0)]) | 0) % 9) | 0);
        for (let cell: number = 0; (cell < 9); (cell = ((cell + 1) | 0))) {
            (board[cell] = (((((x[((block + cell) | 0)] + 66) | 0)) % 3) | 0));
        }
        let captured: number = 0;
        let verified: number = 0;
        if ((board[move] === 0)) {
            (board[move] = 1);
            for (let start: number = 0; (start < 9); (start = ((start + 1) | 0))) {
                let near: number = (((Math.abs(((((start / 3) | 0) - ((move / 3) | 0)) | 0)) | 0) + (Math.abs(((((start % 3) | 0) - ((move % 3) | 0)) | 0)) | 0)) | 0);
                if ((((near !== 1) || (board[start] !== 2)) || ((((verified & (((1 << start) | 0))) | 0)) !== 0))) {
                    continue;
                }
                let group: number = ((1 << start) | 0);
                let pending: number = group;
                let liberty: number = 0;
                while ((pending !== 0)) {
                    let next: number = 0;
                    while (((((pending & (((1 << next) | 0))) | 0)) === 0)) {
                        (next = ((next + 1) | 0));
                    }
                    (pending = ((pending & ((~(((1 << next) | 0))) | 0)) | 0));
                    for (let adjacent: number = 0; (adjacent < 9); (adjacent = ((adjacent + 1) | 0))) {
                        if (((((Math.abs(((((next / 3) | 0) - ((adjacent / 3) | 0)) | 0)) | 0) + (Math.abs(((((next % 3) | 0) - ((adjacent % 3) | 0)) | 0)) | 0)) | 0) !== 1)) {
                            continue;
                        }
                        if ((board[adjacent] === 0)) {
                            (liberty = 1);
                        }
                        else {
                            if (((board[adjacent] === 2) && ((((group & (((1 << adjacent) | 0))) | 0)) === 0))) {
                                (group = ((group | ((1 << adjacent) | 0)) | 0));
                                (pending = ((pending | ((1 << adjacent) | 0)) | 0));
                            }
                        }
                    }
                }
                (verified = ((verified | group) | 0));
                if ((liberty === 0)) {
                    (captured = ((captured | group) | 0));
                }
            }
        }
        (hash = Mix(hash, captured));
        for (let cell: number = 0; (cell < 9); (cell = ((cell + 1) | 0))) {
            (hash = Mix(hash, (((((captured & (((1 << cell) | 0))) | 0)) !== 0) ? 0 : board[cell])));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 10, 10, 10, 10]);
    let values: Int32Array = new Int32Array([2, 0, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 0, 1, 1, 1, 1, 1, 1, 2, 0, 2, 1, 1, 1, 1, 1, 1, 0, 0, 0, 2, 0, 2, 0, 2, 0, 2, 0, 4]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491027;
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
