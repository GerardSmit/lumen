function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (i < n); (i = ((i + 6) | 0))) {
        let end: number = (Math.min(((i + 6) | 0), n) | 0);
        let freeSlots: number = 1;
        for (let depth: number = 1; (depth <= 4); (depth = ((depth + 1) | 0))) {
            (freeSlots = (Math.imul(freeSlots, 2) | 0));
            for (let j: number = i; (j < end); (j = ((j + 1) | 0))) {
                if ((((1 + (((x[j] & 3) | 0))) | 0) === depth)) {
                    (freeSlots = ((freeSlots - 1) | 0));
                }
            }
            if ((freeSlots < 0)) {
                break;
            }
        }
        (hash = Mix(hash, ((freeSlots < 0) ? ((-1) | 0) : freeSlots)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 3, 3, 5, 1]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 0, 2, 2, 2, 0, 1, 2, 3, 3, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489734;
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
