function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let edges: Int32Array = new Int32Array([0, 12, 5, 9, 10, 6, 3, 15]);
    let north: Int32Array = new Int32Array(4);
    north.fill(0);
    let previous: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let column: number = ((i % 4) | 0);
        let west: number = ((column === 0) ? 0 : previous);
        let allowed: number = ((x[i] + 64) | 0);
        let chosen: number = ((-1) | 0);
        for (let tile: number = 0; (tile < 8); (tile = ((tile + 1) | 0))) {
            if (((((((allowed & (((1 << tile) | 0))) | 0)) !== 0) && ((((edges[tile] & 1) | 0)) === west)) && (((((((edges[tile] >> 1) | 0)) & 1) | 0)) === north[column]))) {
                (chosen = tile);
                break;
            }
        }
        (previous = ((chosen < 0) ? 0 : (((((edges[chosen] >> 2) | 0)) & 1) | 0)));
        (north[column] = ((chosen < 0) ? 0 : (((((edges[chosen] >> 3) | 0)) & 1) | 0)));
        (hash = Mix(hash, chosen));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 8, 8, 8]);
    let values: Int32Array = new Int32Array([((-63) | 0), ((-62) | 0), ((-49) | 0), ((-45) | 0), ((-1) | 0), ((-64) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 0, 0, 0, 0, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 64, 64, 64, 64, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491050;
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
