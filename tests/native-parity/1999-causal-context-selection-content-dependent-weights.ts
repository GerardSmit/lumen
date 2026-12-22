function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let tokens: number = ((n / 3) | 0);
    for (let token: number = 0; (token < tokens); (token = ((token + 1) | 0))) {
        let query: number = x[(Math.imul(3, token) | 0)];
        let total: number = 0;
        let sum: number = 0;
        let contributors: number = 0;
        for (let j: number = (Math.max(0, ((token - 2) | 0)) | 0); (j <= token); (j = ((j + 1) | 0))) {
            let key: number = x[(((Math.imul(3, j) | 0) + 1) | 0)];
            let value: number = x[(((Math.imul(3, j) | 0) + 2) | 0)];
            let weight: number = (Math.max(0, ((7 - (Math.abs(((query - key) | 0)) | 0)) | 0)) | 0);
            if ((weight !== 0)) {
                (total = ((total + weight) | 0));
                (sum = ((sum + (Math.imul(weight, value) | 0)) | 0));
                (contributors = ((contributors + 1) | 0));
            }
        }
        (hash = Mix(Mix(hash, ((total === 0) ? 0 : ((sum / total) | 0))), contributors));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 9, 12]);
    let values: Int32Array = new Int32Array([0, 0, 9, 8, 1, 9, 1, 1, 3, 1, 2, 5, 2, 2, 10, 9, 1, ((-2) | 0), 3, 2, 8, 4, 4, 9]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490622;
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
