function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let dots: number = ((x[i] & 3) | 0);
        let power: number = ((x[((i + 1) | 0)] & 3) | 0);
        let ordinary: number = ((1 + (((x[((i + 2) | 0)] & 3) | 0))) | 0);
        let actual: number = ((1 + (((x[((i + 3) | 0)] & 7) | 0))) | 0);
        let numerator: number = (Math.imul(((((((1 << (((dots + 1) | 0))) | 0)) - 1) | 0)), ordinary) | 0);
        let denominator: number = (Math.imul((((1 << (((dots + power) | 0))) | 0)), actual) | 0);
        let common: number = numerator;
        let next: number = denominator;
        while ((next !== 0)) {
            let rest: number = ((common % next) | 0);
            (common = next);
            (next = rest);
        }
        (hash = Mix(Mix(hash, ((numerator / common) | 0)), ((denominator / common) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 1, 2, 1, 2, 2, 3, 3, 7, 3, 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490647;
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
