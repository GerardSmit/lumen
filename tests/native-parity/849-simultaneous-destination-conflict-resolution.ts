function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let a: number = 1;
    let b: number = 6;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let nextA: number = Math.min(Math.max(((a + (((x[i] < 0) ? ((-1) | 0) : ((x[i] > 0) ? 1 : 0)))) | 0), 0), 7);
        let nextB: number = Math.min(Math.max(((b + (((x[((i + 1) | 0)] < 0) ? ((-1) | 0) : ((x[((i + 1) | 0)] > 0) ? 1 : 0)))) | 0), 0), 7);
        if ((nextA !== nextB)) {
            (a = nextA);
            (b = nextB);
        }
        (hash = Mix(Mix(hash, a), b));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 8, 6, 8]);
    let values: Int32Array = new Int32Array([1, ((-1) | 0), 1, ((-1) | 0), 1, ((-1) | 0), 1, ((-1) | 0), 1, ((-1) | 0), 1, ((-1) | 0), 0, ((-1) | 0), 4, 4, 4, 4, 4, 4, 0, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489696;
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
