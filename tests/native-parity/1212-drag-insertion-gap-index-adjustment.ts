function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let order: Int32Array = new Int32Array(8);
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let size: number = ((1 + (((Math.abs(x[i]) | 0) % 8) | 0)) | 0);
        let item: number = (((Math.abs(x[((i + 1) | 0)]) | 0) % size) | 0);
        let gap: number = (((Math.abs(x[((i + 2) | 0)]) | 0) % (((size + 1) | 0))) | 0);
        let target: number = ((gap > item) ? ((gap - 1) | 0) : gap);
        let source: number = 0;
        for (let j: number = 0; (j < size); (j = ((j + 1) | 0))) {
            if ((j === target)) {
                (order[j] = item);
            }
            else {
                if ((source === item)) {
                    (source = ((source + 1) | 0));
                }
                (order[j] = (source++));
            }
        }
        for (let j: number = 0; (j < size); (j = ((j + 1) | 0))) {
            (hash = Mix(hash, order[j]));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([6, 1, 6, 6, 1, 2, 4, 4, 1, 0, 1, 1, 7, 7, 8]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490381;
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
