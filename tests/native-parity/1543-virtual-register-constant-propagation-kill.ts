function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let values: Int32Array = new Int32Array(4);
    let known: number = 0;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let op: number = ((x[i] & 3) | 0);
        let dest: number = ((x[((i + 1) | 0)] & 3) | 0);
        let argument: number = x[((i + 2) | 0)];
        let source: number = ((argument & 3) | 0);
        let bit: number = ((1 << dest) | 0);
        if ((op === 0)) {
            (values[dest] = ((argument & 255) | 0));
            (known = ((known | bit) | 0));
        }
        else {
            if ((op === 1)) {
                (known = ((known & ((~bit) | 0)) | 0));
            }
            else {
                if ((op === 2)) {
                    if ((((((known & (((1 << source) | 0))) | 0)) !== 0) && ((((known & bit) | 0)) !== 0))) {
                        (values[dest] = (((((values[dest] + values[source]) | 0)) & 255) | 0));
                    }
                    else {
                        (known = ((known & ((~bit) | 0)) | 0));
                    }
                }
                else {
                    (hash = Mix(Mix(hash, dest), (((((known & bit) | 0)) !== 0) ? values[dest] : ((-1) | 0))));
                }
            }
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 18, 9, 6]);
    let values: Int32Array = new Int32Array([0, 1, ((-1) | 0), 0, 2, 2, 2, 1, 2, 3, 1, 0, 1, 1, 0, 3, 1, 0, 0, 0, 1, 2, 0, 0, 3, 0, 0, 1, 1, 2, 3, 1, 2]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491062;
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
