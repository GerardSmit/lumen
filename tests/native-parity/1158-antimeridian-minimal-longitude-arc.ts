function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (block < n); (block = ((block + 8) | 0))) {
        let end: number = (Math.min(((block + 8) | 0), n) | 0);
        let occupied: number = 0;
        for (let i: number = block; (i < end); (i = ((i + 1) | 0))) {
            (occupied = ((occupied | ((1 << (((x[i] & 15) | 0))) | 0)) | 0));
        }
        let start: number = 0;
        let largest: number = ((-1) | 0);
        for (let i: number = 0; (i < 16); (i = ((i + 1) | 0))) {
            if (((((occupied & (((1 << i) | 0))) | 0)) === 0)) {
                continue;
            }
            let gap: number = 1;
            while (((gap < 16) && ((((occupied & (((1 << ((((((i - gap) | 0)) & 15) | 0))) | 0))) | 0)) === 0))) {
                (gap = ((gap + 1) | 0));
            }
            if ((gap > largest)) {
                (largest = gap);
                (start = i);
            }
        }
        (hash = Mix(Mix(hash, start), ((16 - largest) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 2, 4, 3, 9]);
    let values: Int32Array = new Int32Array([15, 0, 1, 4, 12, 0, 4, 8, 12, 9, 9, 9, 0, 15, 0, 0, 0, 0, 0, 0, 8]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490423;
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
