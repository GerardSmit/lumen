function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let red: number = (((Math.abs(x[i]) | 0) % 9) | 0);
        let blue: number = (((Math.abs(x[((i + 1) | 0)]) | 0) % 9) | 0);
        let creditA: number = (((((Math.abs(x[((i + 2) | 0)]) | 0) % 9) | 0) + 1) | 0);
        let creditB: number = 7;
        let best: number = 0;
        let selected: number = 0;
        for (let a: number = 0; (((Math.imul(a, 2) | 0) <= red) && (a <= blue)); (a = ((a + 1) | 0))) {
            let b: number = (Math.min(((red - (Math.imul(a, 2) | 0)) | 0), (((((blue - a) | 0)) / 2) | 0)) | 0);
            let score: number = (((Math.imul(a, creditA) | 0) + (Math.imul(b, creditB) | 0)) | 0);
            if ((score > best)) {
                (best = score);
                (selected = a);
            }
        }
        (hash = Mix(Mix(hash, best), selected));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([2, 3, 8, 6, 4, 3, 8, 8, 6, 1, 1, 7, 0, 8, 2]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490611;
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
