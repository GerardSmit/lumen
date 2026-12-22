function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 10) | 0) < n); (i = ((i + 11) | 0))) {
        let payload: number = 0;
        let parity: number = 0;
        for (let bit: number = 0; (bit < 8); (bit = ((bit + 1) | 0))) {
            let level: number = ((x[((((i + 1) | 0) + bit) | 0)] & 1) | 0);
            (payload = ((payload | ((level << bit) | 0)) | 0));
            (parity = ((parity ^ level) | 0));
        }
        let shape: number = ((((((((x[i] & 1) | 0)) !== 0) ? 1 : 0)) | ((((((x[((i + 10) | 0)] & 1) | 0)) === 0) ? 2 : 0))) | 0);
        let flags: number = ((shape | (((parity !== (((x[((i + 9) | 0)] & 1) | 0))) ? 4 : 0))) | 0);
        (hash = Mix(Mix(hash, payload), flags));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 11, 11, 11]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490648;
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
