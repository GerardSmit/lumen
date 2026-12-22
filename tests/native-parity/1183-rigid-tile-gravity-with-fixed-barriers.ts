function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let height: number = ((n / 4) | 0);
    let board: Int32Array = new Int32Array(144);
    board.fill(0);
    for (let column: number = 0; (column < 4); (column = ((column + 1) | 0))) {
        let destination: number = ((height - 1) | 0);
        for (let row: number = ((height - 1) | 0); (row >= 0); (row = ((row - 1) | 0))) {
            let value: number = x[(((Math.imul(4, row) | 0) + column) | 0)];
            if ((value < 0)) {
                (board[(((Math.imul(4, row) | 0) + column) | 0)] = value);
                (destination = ((row - 1) | 0));
            }
            else {
                if ((value > 0)) {
                    (board[(((Math.imul(4, destination) | 0) + column) | 0)] = value);
                    (destination = ((destination - 1) | 0));
                }
            }
        }
    }
    for (let i: number = 0; (i < (Math.imul(4, height) | 0)); (i = ((i + 1) | 0))) {
        (hash = Mix(hash, board[i]));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 16, 16]);
    let values: Int32Array = new Int32Array([1, 2, 3, 4, 7, 0, 0, 5, 0, 1, 0, 0, ((-2) | 0), 0, ((-1) | 0), 0, 0, 0, 0, 0, 4, ((-1) | 0), 0, 0, 5, 0, 2, 0, 0, ((-1) | 0), 0, 0, ((-1) | 0), 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490414;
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
