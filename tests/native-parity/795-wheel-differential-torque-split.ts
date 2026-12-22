function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let demand: number = (Math.abs(x[i]) | 0);
        let leftLimit: number = (Math.abs(x[((i + 1) | 0)]) | 0);
        let rightLimit: number = (Math.abs(x[((i + 2) | 0)]) | 0);
        let left: number = Math.min(Math.max(((demand / 2) | 0), (Math.max(0, ((demand - rightLimit) | 0)) | 0)), (Math.max(leftLimit, ((demand - rightLimit) | 0)) | 0));
        (left = (Math.min(left, leftLimit) | 0));
        let right: number = (Math.min(((demand - left) | 0), rightLimit) | 0);
        (hash = Mix(Mix(hash, left), right));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 15]);
    let values: Int32Array = new Int32Array([44, 9, 40, 44, 40, 9, 45, 2, 3, 11, 30, 30, 3, 0, 6]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489770;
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
