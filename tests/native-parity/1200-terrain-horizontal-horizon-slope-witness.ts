function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let from: number = 0; (from < n); (from = ((from + 1) | 0))) {
        let bestRise: number = 0;
        let bestDistance: number = 1;
        let obstacle: number = ((-1) | 0);
        for (let to: number = ((from + 1) | 0); (to < n); (to = ((to + 1) | 0))) {
            let rise: number = ((x[to] - x[from]) | 0);
            let distance: number = ((to - from) | 0);
            if (((Math.imul(rise, bestDistance) | 0) > (Math.imul(bestRise, distance) | 0))) {
                (bestRise = rise);
                (bestDistance = distance);
                (obstacle = to);
            }
        }
        (hash = Mix(Mix(hash, obstacle), bestRise));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 4, 3, 5, 3]);
    let values: Int32Array = new Int32Array([0, 0, 2, 4, 6, 3, 3, 3, ((-1) | 0), 0, 0, 3, ((-7) | 0), 6, 0, ((-1) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490369;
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
