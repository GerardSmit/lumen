function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let limit: number = ((1 + ((((Math.imul((Math.abs(x[i]) | 0), (Math.abs(x[((i + 1) | 0)]) | 0)) | 0)) % 500) | 0)) | 0);
        let target: number = ((1 + (((Math.imul(7, (Math.abs(x[((i + 2) | 0)]) | 0)) | 0) % limit) | 0)) | 0);
        let place: number = ((target >= 100) ? 100 : ((target >= 10) ? 10 : 1));
        let rank: number = 0;
        let prefix: number = 0;
        while ((place !== 0)) {
            let digit: number = ((((target / place) | 0) % 10) | 0);
            for (let k: number = ((prefix === 0) ? 1 : 0); (k < digit); (k = ((k + 1) | 0))) {
                let low: number = (((Math.imul(10, prefix) | 0) + k) | 0);
                let high: number = ((low + 1) | 0);
                while ((low <= limit)) {
                    (rank = ((rank + (((Math.min(high, ((limit + 1) | 0)) | 0) - low) | 0)) | 0));
                    (low = (Math.imul(low, 10) | 0));
                    (high = (Math.imul(high, 10) | 0));
                }
            }
            (prefix = (((Math.imul(prefix, 10) | 0) + digit) | 0));
            (place = ((place / 10) | 0));
            if ((place !== 0)) {
                (rank = ((rank + 1) | 0));
            }
        }
        (hash = Mix(hash, rank));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([20, 5, 21, 16, 8, 30, 2, 5, 9, 1, 1, 0, 1, 9, 6, 24, 12, 43]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489736;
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
