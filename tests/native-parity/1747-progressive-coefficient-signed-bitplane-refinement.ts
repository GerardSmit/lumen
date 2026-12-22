function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let known: Int32Array = new Int32Array(4);
    let values: Int32Array = new Int32Array(4);
    known.fill(0);
    values.fill(0);
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let index: number = ((x[i] & 3) | 0);
        let plane: number = ((1 << (((x[((i + 1) | 0)] & 7) | 0))) | 0);
        let descriptor: number = ((x[((i + 2) | 0)] & 3) | 0);
        if (((((known[index] & plane) | 0)) === 0)) {
            (known[index] = ((known[index] | plane) | 0));
            if (((((descriptor & 1) | 0)) !== 0)) {
                (values[index] = ((values[index] + ((((values[index] < 0) || (((values[index] === 0) && ((((descriptor & 2) | 0)) !== 0))))) ? ((-plane) | 0) : plane)) | 0));
            }
        }
        (hash = Mix(Mix(Mix(hash, index), known[index]), values[index]));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 12, 6, 9, 3]);
    let values: Int32Array = new Int32Array([1, 5, 3, 1, 2, 1, 1, 2, 1, 1, 0, 1, 0, 4, 1, 0, 1, 3, 2, 4, 0, 2, 4, 3, 2, 2, 3, 3, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490850;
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
