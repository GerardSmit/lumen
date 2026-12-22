function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let indices: Int32Array = new Int32Array(148);
    let values: Int32Array = new Int32Array(148);
    let first: number = 0;
    let end: number = 0;
    let sum: number = 0;
    let best: number = ((n + 1) | 0);
    (indices[end] = 0);
    (values[(end++)] = 0);
    for (let index: number = 1; (index <= n); (index = ((index + 1) | 0))) {
        (sum = ((sum + x[((index - 1) | 0)]) | 0));
        while (((first < end) && (((sum - values[first]) | 0) >= 75))) {
            (best = (Math.min(best, ((index - indices[(first++)]) | 0)) | 0));
        }
        while (((first < end) && (values[((end - 1) | 0)] >= sum))) {
            (end = ((end - 1) | 0));
        }
        (indices[end] = index);
        (values[(end++)] = sum);
    }
    return Mix(2166136261, ((best <= n) ? best : ((-1) | 0)));
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 4, 5, 3]);
    let values: Int32Array = new Int32Array([50, 25, 30, 40, ((-30) | 0), 65, 60, ((-3) | 0), 15, 2, 29, 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489713;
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
