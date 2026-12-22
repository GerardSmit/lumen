function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let rows: Int32Array = new Int32Array([0, 1, 1, 1]);
    let columns: Int32Array = new Int32Array([1, 0, 1, ((-1) | 0)]);
    for (let block: number = 0; (((block + 9) | 0) < n); (block = ((block + 10) | 0))) {
        let move: number = (((Math.abs(x[((block + 9) | 0)]) | 0) % 9) | 0);
        let a: number = x[((block + move) | 0)];
        let row: number = ((move / 3) | 0);
        let column: number = ((move % 3) | 0);
        let lanes: number = 0;
        for (let axis: number = 0; (axis < 4); (axis = ((axis + 1) | 0))) {
            let count: number = 1;
            for (let direction: number = ((-1) | 0); (direction <= 1); (direction = ((direction + 2) | 0))) {
                for (let j: number = 1; (j <= 2); (j = ((j + 1) | 0))) {
                    let y: number = ((row + (Math.imul((Math.imul(direction, j) | 0), rows[axis]) | 0)) | 0);
                    let c: number = ((column + (Math.imul((Math.imul(direction, j) | 0), columns[axis]) | 0)) | 0);
                    if ((((((y < 0) || (y >= 3)) || (c < 0)) || (c >= 3)) || (x[((((block + (Math.imul(3, y) | 0)) | 0) + c) | 0)] !== a))) {
                        break;
                    }
                    (count = ((count + 1) | 0));
                }
            }
            if (((count === 3) && (a !== 0))) {
                (lanes = ((lanes | ((1 << axis) | 0)) | 0));
            }
        }
        (hash = Mix(hash, lanes));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 10, 10, 10]);
    let values: Int32Array = new Int32Array([0, 0, 0, 5, 5, 5, 0, 0, 2, 4, 1, 2, 3, 4, 1, 6, 7, 8, 1, 4, 1, 0, 0, 1, 0, 0, 1, 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491054;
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
