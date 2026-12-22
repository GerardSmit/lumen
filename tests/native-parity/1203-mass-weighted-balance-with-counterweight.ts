function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 4) | 0) < n); (i = ((i + 5) | 0))) {
        let moment: number = (((Math.imul(x[i], (Math.abs(x[((i + 1) | 0)]) | 0)) | 0) + (Math.imul(x[((i + 2) | 0)], (Math.abs(x[((i + 3) | 0)]) | 0)) | 0)) | 0);
        let arm: number = (Math.abs(x[((i + 4) | 0)]) | 0);
        let weight: number = ((moment === 0) ? 0 : ((arm === 0) ? ((-1) | 0) : ((((((((Math.abs(moment) | 0) + arm) | 0) - 1) | 0)) / arm) | 0)));
        let direction: number = ((moment < 0) ? ((-1) | 0) : ((moment > 0) ? 1 : 0));
        (hash = Mix(Mix(hash, direction), weight));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 5, 5, 5]);
    let values: Int32Array = new Int32Array([1, 2, ((-1) | 0), 2, 0, 1, 11, 0, 0, 3, 2, 13, 3, 9, 7, ((-1) | 0), 5, 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490370;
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
