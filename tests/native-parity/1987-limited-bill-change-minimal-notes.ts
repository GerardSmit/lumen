function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let target: number = (((Math.abs(x[i]) | 0) % 45) | 0);
        let stockA: number = (((Math.abs(x[((i + 1) | 0)]) | 0) % 7) | 0);
        let stockB: number = (((Math.abs(x[((i + 2) | 0)]) | 0) % 8) | 0);
        let stockC: number = (((Math.abs(x[((i + 3) | 0)]) | 0) % 9) | 0);
        let chosen: number = ((-1) | 0);
        for (let a: number = 0; ((a <= stockA) && ((Math.imul(11, a) | 0) <= target)); (a = ((a + 1) | 0))) {
            for (let b: number = 0; ((b <= stockB) && ((((Math.imul(11, a) | 0) + (Math.imul(5, b) | 0)) | 0) <= target)); (b = ((b + 1) | 0))) {
                let difference: number = ((((target - (Math.imul(11, a) | 0)) | 0) - (Math.imul(5, b) | 0)) | 0);
                if (((((difference % 2) | 0) === 0) && (((difference / 2) | 0) <= stockC))) {
                    let count: number = ((((a + b) | 0) + ((difference / 2) | 0)) | 0);
                    if (((chosen < 0) || (count < chosen))) {
                        (chosen = count);
                    }
                }
            }
        }
        (hash = Mix(hash, chosen));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([14, 1, 1, 7, 6, 0, 0, 3, 7, 0, 1, 1, 0, 0, 0, 0, 1, 5, 6, 8]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490610;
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
