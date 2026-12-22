function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let translation: Int32Array = new Int32Array([0, 2, 7, 13, 19]);
    let cursor: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let endpoint: number = ((cursor + x[i]) | 0);
        let cycles: number = ((endpoint / 5) | 0);
        (endpoint = ((endpoint % 5) | 0));
        if ((endpoint < 0)) {
            (endpoint = ((endpoint + 5) | 0));
            (cycles = ((cycles - 1) | 0));
        }
        let displacement: number = (((((Math.imul(28, cycles) | 0) + translation[endpoint]) | 0) - translation[cursor]) | 0);
        (cursor = endpoint);
        (hash = Mix(Mix(hash, cursor), displacement));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 1, 5, 3]);
    let values: Int32Array = new Int32Array([5, ((-5) | 0), ((-1) | 0), 1, 4, 1, ((-1) | 0), 16, ((-26) | 0), 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489723;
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
