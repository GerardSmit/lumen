function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let edges: Int32Array = new Int32Array(16);
    for (let block: number = 0; (block < n); (block = ((block + 12) | 0))) {
        for (let k: number = 0; (k < 16); (k = ((k + 1) | 0))) {
            (edges[k] = 0);
        }
        let end: number = (Math.min(((block + 12) | 0), n) | 0);
        for (let i: number = block; (((i + 2) | 0) < end); (i = ((i + 3) | 0))) {
            let a: number = ((x[i] & 3) | 0);
            let b: number = ((x[((i + 1) | 0)] & 3) | 0);
            let c: number = ((x[((i + 2) | 0)] & 3) | 0);
            if ((((a === b) || (a === c)) || (b === c))) {
                continue;
            }
            (edges[(((Math.imul(4, a) | 0) + b) | 0)] = ((edges[(((Math.imul(4, a) | 0) + b) | 0)] + 1) | 0));
            (edges[(((Math.imul(4, b) | 0) + c) | 0)] = ((edges[(((Math.imul(4, b) | 0) + c) | 0)] + 1) | 0));
            (edges[(((Math.imul(4, c) | 0) + a) | 0)] = ((edges[(((Math.imul(4, c) | 0) + a) | 0)] + 1) | 0));
        }
        let open: number = 0;
        let paired: number = 0;
        let malformed: number = 0;
        for (let u: number = 0; (u < 4); (u = ((u + 1) | 0))) {
            for (let v: number = ((u + 1) | 0); (v < 4); (v = ((v + 1) | 0))) {
                let outward: number = edges[(((Math.imul(4, u) | 0) + v) | 0)];
                let inward: number = edges[(((Math.imul(4, v) | 0) + u) | 0)];
                if ((((outward + inward) | 0) === 1)) {
                    (open = ((open + 1) | 0));
                }
                else {
                    if ((((outward + inward) | 0) > 1)) {
                        if (((outward === 1) && (inward === 1))) {
                            (paired = ((paired + 1) | 0));
                        }
                        else {
                            (malformed = ((malformed + 1) | 0));
                        }
                    }
                }
            }
        }
        (hash = Mix(Mix(Mix(hash, open), paired), malformed));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 6, 9, 3]);
    let values: Int32Array = new Int32Array([0, 1, 2, 1, 0, 3, 0, 1, 2, 0, 1, 3, 0, 1, 2, 1, 0, 3, 1, 0, 2, 0, 0, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490655;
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
