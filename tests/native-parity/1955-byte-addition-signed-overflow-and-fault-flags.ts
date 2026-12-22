function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let a: number = (((((x[i] + 128) | 0)) & 255) | 0);
        let b: number = (((((x[((i + 1) | 0)] + 128) | 0)) & 255) | 0);
        let sum: number = ((a + b) | 0);
        let value: number = ((sum & 255) | 0);
        let carry: number = ((sum > 255) ? 1 : 0);
        let overflow: number = ((((((((((~(((a ^ b) | 0))) | 0) & (((a ^ value) | 0))) | 0)) & 128) | 0)) !== 0) ? 2 : 0);
        let zero: number = ((value === 0) ? 4 : 0);
        let negative: number = (((((value & 128) | 0)) !== 0) ? 8 : 0);
        (hash = Mix(Mix(hash, value), ((((((carry | overflow) | 0) | zero) | 0) | negative) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 2, 2, 2]);
    let values: Int32Array = new Int32Array([((-1) | 0), ((-1) | 0), 4, 4, 32, ((-32) | 0), ((-128) | 0), ((-128) | 0), 127, ((-127) | 0), ((-64) | 0), ((-64) | 0), 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490642;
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
