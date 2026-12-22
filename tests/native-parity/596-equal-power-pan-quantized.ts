function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let gains: Int32Array = new Int32Array([1000, 981, 924, 831, 707, 556, 383, 195, 0]);
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let pan: number = ((Math.min(Math.max(x[((i + 1) | 0)], ((-4) | 0)), 4) + 4) | 0);
        let left: number = gains[pan];
        let right: number = gains[((8 - pan) | 0)];
        (hash = Mix(Mix(hash, (((Math.imul(x[i], left) | 0) / 1000) | 0)), (((Math.imul(x[i], right) | 0) / 1000) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 22]);
    let values: Int32Array = new Int32Array([30, 100, ((-9) | 0), 100, ((-4) | 0), 100, ((-3) | 0), ((-70) | 0), ((-2) | 0), 200, ((-1) | 0), ((-250) | 0), 0, 100, 1, ((-200) | 0), 2, 200, 3, 100, 4, ((-140) | 0), 9]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489957;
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
