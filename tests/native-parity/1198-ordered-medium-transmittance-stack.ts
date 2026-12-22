function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let observed: number = 0;
    let transmittance: number = 64;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let density: number = Math.min(Math.max((Math.abs(x[i]) | 0), 0), 64);
        let emission: number = x[((i + 1) | 0)];
        (observed = ((observed + (((Math.imul((Math.imul(transmittance, density) | 0), emission) | 0) / 4096) | 0)) | 0));
        (transmittance = (((Math.imul(transmittance, (((64 - density) | 0))) | 0) / 64) | 0));
        (hash = Mix(Mix(hash, observed), transmittance));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 6]);
    let values: Int32Array = new Int32Array([64, 10, 64, ((-32) | 0), 32, 20, 32, ((-20) | 0), 0, ((-12) | 0), 0, 14, 1, 1, 56, 60, 8, ((-9) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490399;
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
