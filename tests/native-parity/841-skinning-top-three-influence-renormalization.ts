function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let rank: Int32Array = new Int32Array(3);
    for (let i: number = 0; (((i + 4) | 0) < n); (i = ((i + 5) | 0))) {
        let selected: number = 0;
        let total: number = 0;
        for (let j: number = 0; (j < 3); (j = ((j + 1) | 0))) {
            let best: number = ((-1) | 0);
            for (let k: number = 0; (k < 5); (k = ((k + 1) | 0))) {
                if ((((((selected & (((1 << k) | 0))) | 0)) === 0) && (((best < 0) || ((Math.abs(x[((i + k) | 0)]) | 0) > (Math.abs(x[((i + best) | 0)]) | 0)))))) {
                    (best = k);
                }
            }
            (rank[j] = best);
            (selected = ((selected | ((1 << best) | 0)) | 0));
            (total = ((total + (Math.abs(x[((i + best) | 0)]) | 0)) | 0));
        }
        let remainder: number = ((total > 0) ? 255 : 0);
        for (let j: number = 0; (j < 3); (j = ((j + 1) | 0))) {
            let quantized: number = ((j === 2) ? remainder : ((total === 0) ? 0 : (((Math.imul(255, (Math.abs(x[((i + rank[j]) | 0)]) | 0)) | 0) / total) | 0)));
            (remainder = ((remainder - quantized) | 0));
            (hash = Mix(Mix(hash, rank[j]), quantized));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 5, 5, 5]);
    let values: Int32Array = new Int32Array([5, 5, 0, 5, 5, 0, 0, 0, 0, 0, 9, 1, 3, 2, 5, 1, 1, 1, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489720;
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
