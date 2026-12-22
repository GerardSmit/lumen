function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let occupied: number = 0;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        if (((((i % 16) | 0)) === 0)) {
            (occupied = 0);
        }
        let width: number = ((1 + (((x[i] & 1) | 0))) | 0);
        let height: number = ((1 + (((x[((i + 1) | 0)] & 1) | 0))) | 0);
        let hit: number = ((-1) | 0);
        for (let location: number = 0; (location < 12); (location = ((location + 1) | 0))) {
            let row: number = ((location / 4) | 0);
            let col: number = ((location % 4) | 0);
            if (((((row + height) | 0) > 3) || (((col + width) | 0) > 4))) {
                continue;
            }
            let line: number = ((((((((1 << width) | 0)) - 1) | 0)) << location) | 0);
            let patch: number = ((height === 2) ? ((line | (((line << 4) | 0))) | 0) : line);
            if (((((occupied & patch) | 0)) !== 0)) {
                continue;
            }
            (occupied = ((occupied | patch) | 0));
            (hit = location);
            break;
        }
        (hash = Mix(Mix(hash, hit), occupied));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 8, 20]);
    let values: Int32Array = new Int32Array([1, 1, 1, 0, 0, 1, 0, 0, 1, 1, 1, 1, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490403;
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
