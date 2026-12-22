function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let center: number = 0;
    let local: number = 0;
    let companion: number = 13;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        (local = ((local + x[i]) | 0));
        let shift: number = ((local >= 0) ? (Math.imul(((local / 16) | 0), 16) | 0) : ((-((Math.imul((((((((-local) | 0) + 15) | 0)) / 16) | 0), 16) | 0))) | 0));
        (center = ((center + shift) | 0));
        (local = ((local - shift) | 0));
        (companion = ((companion - shift) | 0));
        (hash = Mix(Mix(Mix(hash, center), local), companion));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 3, 3]);
    let values: Int32Array = new Int32Array([((-1) | 0), 1, 15, 1, 16, ((-32) | 0), ((-16) | 0), ((-16) | 0), 32, 17, 0, ((-36) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489724;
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
