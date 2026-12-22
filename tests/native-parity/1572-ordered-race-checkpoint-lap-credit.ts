function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let expected: number = 0;
    let laps: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let checkpoint: number = ((x[i] & 3) | 0);
        let direction: number = ((x[i] < 0) ? ((-1) | 0) : 1);
        let credited: number = (((checkpoint === expected) && (direction > 0)) ? 1 : 0);
        if ((credited !== 0)) {
            (expected = ((expected + 1) | 0));
            if ((expected === 4)) {
                (expected = 0);
                (laps = ((laps + 1) | 0));
            }
        }
        (hash = Mix(Mix(Mix(hash, credited), expected), laps));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 9, 5, 7]);
    let values: Int32Array = new Int32Array([((-4) | 0), 0, 0, 2, 1, ((-2) | 0), 2, 3, 3, 0, 1, 2, ((-1) | 0), 3, 3, 2, 1, 0, 1, 2, 3]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491029;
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
