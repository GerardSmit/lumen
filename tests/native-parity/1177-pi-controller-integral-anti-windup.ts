function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let integral: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let error: number = x[i];
        let candidate: number = ((integral + error) | 0);
        let raw: number = (((Math.imul(2, error) | 0) + ((candidate / 4) | 0)) | 0);
        if (((((raw > 24) && (error > 0))) || (((raw < ((-24) | 0)) && (error < 0))))) {
            (candidate = integral);
        }
        (integral = candidate);
        let output: number = Math.min(Math.max((((Math.imul(2, error) | 0) + ((integral / 4) | 0)) | 0), ((-24) | 0)), 24);
        (hash = Mix(Mix(hash, output), integral));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 4, 5, 5]);
    let values: Int32Array = new Int32Array([20, 20, 20, 0, ((-1) | 0), ((-20) | 0), ((-20) | 0), 1, 1, 9, 9, 9, 9, ((-2) | 0), ((-9) | 0), ((-9) | 0), ((-9) | 0), ((-9) | 0), 2]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490408;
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
