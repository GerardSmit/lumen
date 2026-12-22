function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    if ((n < 2)) {
        return Mix(2166136261, 0);
    }
    let left: number = 0;
    let right: number = ((n - 1) | 0);
    while (((((left + 1) | 0) < n) && (x[left] <= x[((left + 1) | 0)]))) {
        (left = ((left + 1) | 0));
    }
    if ((((left + 1) | 0) === n)) {
        return Mix(2166136261, 0);
    }
    while (((right > 0) && (x[((right - 1) | 0)] <= x[right]))) {
        (right = ((right - 1) | 0));
    }
    let best: number = (Math.min(((((n - 1) | 0) - left) | 0), right) | 0);
    for (let i: number = 0; ((i <= left) && (right < n)); (i = ((i + 1) | 0))) {
        while (((right < n) && (x[i] > x[right]))) {
            (right = ((right + 1) | 0));
        }
        (best = (Math.min(best, ((((right - i) | 0) - 1) | 0)) | 0));
    }
    return Mix(2166136261, best);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 3, 5, 6, 4]);
    let values: Int32Array = new Int32Array([1, 1, 1, 1, 1, 3, 2, 1, 3, 2, 2, 4, 0, 2, 2, 5, 4, 3, 2]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489742;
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
