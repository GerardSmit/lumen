function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let mask: number = 0;
        let root: number = ((-1) | 0);
        let kind: number = ((-1) | 0);
        for (let j: number = 0; (j < 3); (j = ((j + 1) | 0))) {
            (mask = ((mask | ((1 << ((((((((x[((i + j) | 0)] % 12) | 0) + 12) | 0)) % 12) | 0))) | 0)) | 0));
        }
        for (let candidate: number = 0; (candidate < 12); (candidate = ((candidate + 1) | 0))) {
            let relative: number = ((((((((mask >> candidate) | 0)) | (((mask << (((12 - candidate) | 0))) | 0))) | 0)) & 4095) | 0);
            let type: number = ((relative === 145) ? 0 : ((relative === 137) ? 1 : ((relative === 73) ? 2 : ((relative === 273) ? 3 : ((-1) | 0)))));
            if ((type >= 0)) {
                (root = candidate);
                (kind = type);
                break;
            }
        }
        (hash = Mix(Mix(hash, root), kind));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([0, 4, 7, 4, 7, 12, 0, ((-9) | 0), 7, 0, 4, 8, 0, 3, 6, 1, 1, 1, 9, 0, 4]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490645;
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
