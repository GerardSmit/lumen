function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let positions: Int32Array = new Int32Array(147);
    let count: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        if ((x[i] > 0)) {
            (positions[count] = ((i - count) | 0));
            (count = ((count + 1) | 0));
        }
    }
    if ((count === 0)) {
        return Mix(2166136261, 0);
    }
    let median: number = positions[((count / 2) | 0)];
    let cost: number = 0;
    for (let i: number = 0; (i < count); (i = ((i + 1) | 0))) {
        (cost = ((cost + (Math.abs(((positions[i] - median) | 0)) | 0)) | 0));
    }
    return Mix(2166136261, cost);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 3, 7, 7]);
    let values: Int32Array = new Int32Array([4, 1, 1, 1, ((-1) | 0), 9, 0, 0, 7, 0, 1, 1, 0, 1, 1, 1, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489717;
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
