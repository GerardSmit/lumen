function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let value: Int32Array = new Int32Array(4);
    let source: Int32Array = new Int32Array(4);
    for (let i: number = 0; (((i + 7) | 0) < n); (i = ((i + 8) | 0))) {
        for (let r: number = 0; (r < 4); (r = ((r + 1) | 0))) {
            (value[r] = x[((i + r) | 0)]);
            (source[r] = ((x[((((i + 4) | 0) + r) | 0)] & 3) | 0));
        }
        let pending: number = 0;
        let saved: number = 0;
        let cycles: number = 0;
        for (let r: number = 0; (r < 4); (r = ((r + 1) | 0))) {
            if ((source[r] !== r)) {
                (pending = ((pending | ((1 << r) | 0)) | 0));
            }
        }
        while ((pending !== 0)) {
            let used: number = 0;
            let first: number = ((-1) | 0);
            for (let r: number = 0; (r < 4); (r = ((r + 1) | 0))) {
                if (((((pending & (((1 << r) | 0))) | 0)) !== 0)) {
                    if ((first < 0)) {
                        (first = r);
                    }
                    (used = ((used | ((1 << source[r]) | 0)) | 0));
                }
            }
            let safe: number = ((pending & ((~used) | 0)) | 0);
            if ((safe === 0)) {
                (saved = value[first]);
                (cycles = ((cycles + 1) | 0));
                for (let r: number = 0; (r < 4); (r = ((r + 1) | 0))) {
                    if ((((((pending & (((1 << r) | 0))) | 0)) !== 0) && (source[r] === first))) {
                        (source[r] = 4);
                    }
                }
                continue;
            }
            let destination: number = 0;
            while (((((safe & (((1 << destination) | 0))) | 0)) === 0)) {
                (destination = ((destination + 1) | 0));
            }
            let from: number = source[destination];
            (value[destination] = ((from === 4) ? saved : value[from]));
            (pending = ((pending & ((~(((1 << destination) | 0))) | 0)) | 0));
        }
        for (let r: number = 0; (r < 4); (r = ((r + 1) | 0))) {
            (hash = Mix(hash, value[r]));
        }
        (hash = Mix(hash, cycles));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 8, 8, 8, 8]);
    let values: Int32Array = new Int32Array([10, 20, 30, 40, 1, 0, 3, 2, 10, 20, 30, 40, 0, 1, 2, 3, 7, 8, 2, 1, 1, 1, 0, 2, 10, ((-5) | 0), 13, 44, 1, 2, 3, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491067;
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
