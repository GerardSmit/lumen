function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let numerator: number = x[i];
        let divisor: number = x[((i + 1) | 0)];
        if ((divisor === 0)) {
            (hash = Mix(hash, ((-999) | 0)));
            continue;
        }
        let quotient: number = ((numerator / divisor) | 0);
        let remainder: number = ((numerator % divisor) | 0);
        let lower: number = quotient;
        let upper: number = quotient;
        if ((remainder !== 0)) {
            if ((((numerator < 0)) !== ((divisor < 0)))) {
                (lower = ((lower - 1) | 0));
            }
            else {
                (upper = ((upper + 1) | 0));
            }
        }
        (hash = Mix(Mix(Mix(hash, lower), upper), remainder));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 2, 2, 2]);
    let values: Int32Array = new Int32Array([1, 2, ((-1) | 0), 2, 1, ((-2) | 0), ((-1) | 0), ((-2) | 0), 4, ((-2) | 0), 0, 2, 7, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490388;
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
