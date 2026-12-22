function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let capture: number = ((-1) | 0);
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let kind: number = ((x[i] & 3) | 0);
        let hit: number = ((x[((i + 1) | 0)] < 0) ? ((-1) | 0) : ((x[((i + 1) | 0)] & 7) | 0));
        let delivered: number = 0;
        if ((kind === 0)) {
            (capture = hit);
            (delivered = hit);
        }
        else {
            (delivered = ((capture >= 0) ? capture : hit));
            if (((kind === 2) || (kind === 3))) {
                (capture = ((-1) | 0));
            }
        }
        (hash = Mix(Mix(hash, delivered), capture));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 8, 6, 6]);
    let values: Int32Array = new Int32Array([0, 2, 1, 3, 2, 7, 1, 5, 0, 4, 3, ((-2) | 0), 1, ((-1) | 0), 0, ((-3) | 0), 1, 7, 2, 5]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491037;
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
