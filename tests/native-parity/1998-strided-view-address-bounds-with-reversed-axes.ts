function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 5) | 0) < n); (i = ((i + 6) | 0))) {
        let baseOffset: number = x[i];
        let capacity: number = (Math.abs(x[((i + 1) | 0)]) | 0);
        let rows: number = ((x[((i + 2) | 0)] & 3) | 0);
        let columns: number = ((x[((i + 3) | 0)] & 3) | 0);
        if (((rows === 0) || (columns === 0))) {
            let ok: number = (((baseOffset >= 0) && (baseOffset <= capacity)) ? 1 : 0);
            (hash = Mix(Mix(Mix(hash, ok), baseOffset), baseOffset));
            continue;
        }
        let r: number = (Math.imul((((rows - 1) | 0)), x[((i + 4) | 0)]) | 0);
        let c: number = (Math.imul((((columns - 1) | 0)), x[((i + 5) | 0)]) | 0);
        let minimum: number = ((((baseOffset + (Math.min(r, 0) | 0)) | 0) + (Math.min(c, 0) | 0)) | 0);
        let maximum: number = ((((baseOffset + (Math.max(r, 0) | 0)) | 0) + (Math.max(c, 0) | 0)) | 0);
        (hash = Mix(Mix(Mix(hash, (((minimum >= 0) && (maximum < capacity)) ? 1 : 0)), minimum), maximum));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 6, 6, 6, 6]);
    let values: Int32Array = new Int32Array([4, 4, 0, 3, 1, 0, 0, 9, 3, 1, 5, 0, 1, 7, 3, 2, ((-1) | 0), 2, 5, 11, 3, 3, 1, 2, 4, 4, 1, 1, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490623;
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
