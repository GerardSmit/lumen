function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (block < n); (block = ((block + 8) | 0))) {
        let sum: number = 0;
        let count: number = 0;
        let error: number = 0;
        let end: number = (Math.min(((block + 8) | 0), n) | 0);
        for (let i: number = block; (((i + 1) | 0) < end); (i = ((i + 2) | 0))) {
            let kind: number = ((x[i] & 3) | 0);
            if ((kind === 0)) {
                (sum = ((sum + x[((i + 1) | 0)]) | 0));
                (count = ((count + 1) | 0));
            }
            else {
                if (((kind === 3) && (error === 0))) {
                    (error = ((((((Math.abs(x[((i + 1) | 0)]) | 0) & 3) | 0)) + 1) | 0));
                }
            }
        }
        (hash = Mix(Mix(Mix(hash, error), count), ((error === 0) ? sum : 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 8, 8, 4, 2]);
    let values: Int32Array = new Int32Array([1, 45, 2, 25, 0, 0, 0, 8, 3, 0, 3, 2, 1, ((-1) | 0), 0, 9, 0, ((-3) | 0), 0, 3, 1, 9]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490375;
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
