function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let older: number = 0;
    let previous: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let current: number = ((x[i] - older) | 0);
        (older = previous);
        (previous = current);
    }
    return Mix(2166136261, (((Math.imul(previous, previous) | 0) + (Math.imul(older, older) | 0)) | 0));
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 1, 2]);
    let values: Int32Array = new Int32Array([5, 0, 5, 0, 0, 9, 0, ((-9) | 0), 4, 4, 4, 4, ((-7) | 0), 0, ((-7) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489980;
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
