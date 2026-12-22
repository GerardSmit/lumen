function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let active: number = ((x[i] & 63) | 0);
        let previous: number = (((Math.abs(x[((i + 1) | 0)]) | 0) % 6) | 0);
        let direction: number = ((x[((i + 2) | 0)] < 0) ? ((-1) | 0) : 1);
        let next: number = ((-1) | 0);
        for (let k: number = 1; (k <= 6); (k = ((k + 1) | 0))) {
            let candidate: number = (((((((previous + (Math.imul(direction, k) | 0)) | 0) + 6) | 0)) % 6) | 0);
            if (((((active & (((1 << candidate) | 0))) | 0)) !== 0)) {
                (next = candidate);
                break;
            }
        }
        (hash = Mix(hash, next));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([2, 1, 1, 1, 0, ((-1) | 0), ((-32) | 0), 5, 1, 17, 0, ((-1) | 0), 0, 2, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490406;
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
