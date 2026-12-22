function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 4) | 0) < n); (i = ((i + 5) | 0))) {
        let center: number = x[i];
        let radius: number = (Math.abs(x[((i + 1) | 0)]) | 0);
        let firstLimit: number = (Math.abs(x[((i + 2) | 0)]) | 0);
        let secondLimit: number = ((firstLimit + (Math.abs(x[((i + 3) | 0)]) | 0)) | 0);
        let thirdLimit: number = ((secondLimit + (Math.abs(x[((i + 4) | 0)]) | 0)) | 0);
        let far: number = ((center + radius) | 0);
        let index: number = ((((center - radius) | 0) < 0) ? ((-1) | 0) : ((far <= firstLimit) ? 0 : ((far <= secondLimit) ? 1 : ((far <= thirdLimit) ? 2 : ((-1) | 0)))));
        (hash = Mix(hash, index));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 5, 5, 5, 5]);
    let values: Int32Array = new Int32Array([11, 7, 15, 12, 10, 4, 2, 6, 9, 10, 3, 6, 32, 1, 2, 4, 9, 10, 1, 1, 0, 0, 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491032;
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
