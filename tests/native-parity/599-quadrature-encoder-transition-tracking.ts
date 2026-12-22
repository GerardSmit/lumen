function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let position: number = 0;
    let invalid: number = 0;
    let phase: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let next: number = ((x[i] & 3) | 0);
        let difference: number = ((next ^ phase) | 0);
        if ((difference === 3)) {
            (invalid = ((invalid + 1) | 0));
        }
        else {
            if ((difference !== 0)) {
                let clockwise: number = ((((((((phase & 1) | 0)) ^ ((((((next >> 1) | 0)) & 1) | 0))) | 0)) === 0) ? 1 : ((-1) | 0));
                (position = ((position + clockwise) | 0));
            }
        }
        (phase = next);
        (hash = Mix(hash, position));
    }
    return Mix(hash, invalid);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 5, 7, 4]);
    let values: Int32Array = new Int32Array([0, 1, 3, 2, 0, 0, 2, 3, 1, 0, 0, 0, 3, 3, 2, 1, 0, ((-1) | 0), ((-1) | 0), 0, ((-2) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489958;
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
