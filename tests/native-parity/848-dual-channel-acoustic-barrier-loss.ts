function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let primary: number = (Math.abs(x[i]) | 0);
        let secondary: number = (Math.abs(x[((i + 1) | 0)]) | 0);
        let shield: number = (Math.abs(x[((i + 2) | 0)]) | 0);
        let baffle: number = (Math.abs(x[((i + 3) | 0)]) | 0);
        let direct: number = (Math.max(0, ((((primary - shield) | 0) - ((baffle / 2) | 0)) | 0)) | 0);
        let reflected: number = (Math.max(0, ((((secondary - baffle) | 0) - ((shield / 3) | 0)) | 0)) | 0);
        (hash = Mix(Mix(hash, direct), reflected));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([40, 40, 10, 10, 4, 4, 16, 31, 0, 40, 4, 0, 40, 0, 0, 40]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489697;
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
