function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let tangential: number = x[i];
        let normal: number = (Math.max(0, x[((i + 1) | 0)]) | 0);
        let coefficient: number = (((((x[((i + 2) | 0)] & 15) | 0)) + 1) | 0);
        let inertia: number = ((1 + (((x[((i + 3) | 0)] & 3) | 0))) | 0);
        let cap: number = (((Math.imul(normal, coefficient) | 0) / 8) | 0);
        let requested: number = (Math.imul(((-tangential) | 0), inertia) | 0);
        let impulse: number = Math.min(Math.max(requested, ((-cap) | 0)), cap);
        (hash = Mix(Mix(hash, impulse), (((Math.imul(tangential, inertia) | 0) + impulse) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([((-10) | 0), 16, 7, 0, 10, 16, 7, 0, 12, ((-1) | 0), 7, 3, 8, 3, 7, 1, ((-8) | 0), 10, 7, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491041;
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
