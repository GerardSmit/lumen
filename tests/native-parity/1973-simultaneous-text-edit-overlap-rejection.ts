function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let starts: Int32Array = new Int32Array(3);
    let stops: Int32Array = new Int32Array(3);
    for (let block: number = 0; (block < n); (block = ((block + 9) | 0))) {
        let count: number = 0;
        let accepted: number = 0;
        let delta: number = 0;
        let end: number = (Math.min(((block + 9) | 0), n) | 0);
        for (let i: number = block; (((i + 2) | 0) < end); (i = ((i + 3) | 0))) {
            let begin: number = (((Math.abs(x[i]) | 0) % 12) | 0);
            let size: number = ((1 + (((x[((i + 1) | 0)] & 3) | 0))) | 0);
            let finish: number = ((begin + size) | 0);
            let inserted: number = ((x[((i + 2) | 0)] & 7) | 0);
            let available: number = ((finish <= 12) ? 1 : 0);
            for (let j: number = 0; (j < count); (j = ((j + 1) | 0))) {
                if (((begin < stops[j]) && (starts[j] < finish))) {
                    (available = 0);
                }
            }
            if ((available !== 0)) {
                (starts[count] = begin);
                (stops[(count++)] = finish);
                (delta = ((delta + ((inserted - size) | 0)) | 0));
                (accepted = ((accepted + 1) | 0));
            }
            (hash = Mix(Mix(hash, available), ((12 + delta) | 0)));
        }
        (hash = Mix(hash, accepted));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 9, 9, 9]);
    let values: Int32Array = new Int32Array([0, 1, 4, 2, 2, 1, 10, 3, 6, 1, 1, 4, 3, 1, 4, 4, 1, 4, 12, 0, 0, 5, 3, 7, 9, 2, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490628;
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
