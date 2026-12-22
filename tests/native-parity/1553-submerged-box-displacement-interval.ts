function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let baseHeight: number = x[i];
        let height: number = (Math.abs(x[((i + 1) | 0)]) | 0);
        let area: number = (Math.abs(x[((i + 2) | 0)]) | 0);
        let water: number = x[((i + 3) | 0)];
        let submerged: number = Math.min(Math.max(((water - baseHeight) | 0), 0), height);
        let volume: number = (Math.imul(area, submerged) | 0);
        let centroid: number = ((volume === 0) ? 0 : (((Math.imul(2, baseHeight) | 0) + submerged) | 0));
        (hash = Mix(Mix(hash, volume), centroid));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([((-5) | 0), 12, 8, ((-2) | 0), 5, 4, 8, ((-3) | 0), 6, 0, 4, 6, ((-5) | 0), 4, 8, 2, ((-4) | 0), 3, 0, ((-1) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491040;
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
