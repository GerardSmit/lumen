function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let red: number = Math.min(Math.max(((x[i] + 32) | 0), 0), 63);
        let green: number = Math.min(Math.max(((x[((i + 1) | 0)] + 32) | 0), 0), 63);
        let blue: number = Math.min(Math.max(((x[((i + 2) | 0)] + 32) | 0), 0), 63);
        let excess: number = ((green - (Math.max(red, blue) | 0)) | 0);
        let alpha: number = ((excess >= 24) ? 0 : 255);
        if (((alpha !== 0) && (excess >= 8))) {
            (green = ((green - ((excess - 7) | 0)) | 0));
        }
        (hash = Mix(Mix(Mix(Mix(hash, red), green), blue), alpha));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 9, 3, 3]);
    let values: Int32Array = new Int32Array([((-32) | 0), 31, ((-32) | 0), ((-4) | 0), 20, ((-7) | 0), 0, 8, 0, 0, 7, 0, 20, 10, 5]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489756;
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
