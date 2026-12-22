function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 4) | 0) < n); (i = ((i + 5) | 0))) {
        let root: number = ((x[i] % 5) | 0);
        let leading: number = x[((i + 1) | 0)];
        let middle: number = ((x[((i + 2) | 0)] + (Math.imul(root, leading) | 0)) | 0);
        let constant: number = ((x[((i + 3) | 0)] + (Math.imul(root, middle) | 0)) | 0);
        let remainder: number = ((x[((i + 4) | 0)] + (Math.imul(root, constant) | 0)) | 0);
        (hash = Mix(Mix(Mix(Mix(hash, leading), middle), constant), remainder));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 5, 5, 5]);
    let values: Int32Array = new Int32Array([2, 1, ((-6) | 0), 11, ((-6) | 0), ((-4) | 0), 3, 7, 0, ((-12) | 0), 0, 2, 2, 2, 2, 4, ((-9) | 0), 0, 9, 10]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490060;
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
