function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let counts: Int32Array = new Int32Array(8);
    counts.fill(0);
    let total: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let bin: number = (((((x[i] + 64) | 0)) & 7) | 0);
        (total = ((total + bin) | 0));
        (counts[bin] = ((counts[bin] + 1) | 0));
    }
    let left: number = 0;
    let sum: number = 0;
    let best: number = ((-1) | 0);
    let bestNumerator: bigint = BigInt(0);
    let bestDenominator: bigint = BigInt(1);
    for (let bin: number = 0; (bin < 7); (bin = ((bin + 1) | 0))) {
        let count: number = counts[bin];
        (left = ((left + count) | 0));
        (sum = ((sum + (Math.imul(count, bin) | 0)) | 0));
        if (((left === 0) || (left === n))) {
            continue;
        }
        let delta: bigint = BigInt((((Math.imul(sum, n) | 0) - (Math.imul(total, left) | 0)) | 0));
        let numerator: bigint = BigInt.asIntN(64, (delta * delta));
        let denominator: bigint = BigInt((Math.imul(left, (((n - left) | 0))) | 0));
        if (((best < 0) || (BigInt.asIntN(64, (numerator * bestDenominator)) > BigInt.asIntN(64, (bestNumerator * denominator))))) {
            (best = bin);
            (bestNumerator = numerator);
            (bestDenominator = denominator);
        }
    }
    return Mix(2166136261, best);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 2, 4, 7, 8]);
    let values: Int32Array = new Int32Array([0, 7, 7, 0, 0, 7, 7, 1, 1, 1, 3, 7, 7, 7, 0, 1, 2, 3, 4, 5, 6, 7]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489963;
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
