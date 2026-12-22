function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let first: number = (((((x[i] + 64) | 0)) | ((((((x[((i + 1) | 0)] + 64) | 0)) << 8) | 0))) | 0);
        let second: number = (((((x[((i + 2) | 0)] + 64) | 0)) | ((((((x[((i + 3) | 0)] + 64) | 0)) << 8) | 0))) | 0);
        let output: number = 0;
        for (let shift: number = 0; (shift < 16); (shift = ((shift + 4) | 0))) {
            let a: number = ((((((((first >> shift) | 0)) & 15) | 0)) ^ 8) | 0);
            let b: number = ((((((((second >> shift) | 0)) & 15) | 0)) ^ 8) | 0);
            let sum: number = Math.min(Math.max(((((a + b) | 0) - 16) | 0), ((-8) | 0)), 7);
            (output = ((output | (((((sum & 15) | 0)) << shift) | 0)) | 0));
        }
        (hash = Mix(hash, output));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([((-56) | 0), ((-56) | 0), ((-56) | 0), ((-56) | 0), ((-57) | 0), ((-57) | 0), ((-57) | 0), ((-57) | 0), ((-49) | 0), ((-47) | 0), ((-48) | 0), ((-32) | 0), 0, 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489735;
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
