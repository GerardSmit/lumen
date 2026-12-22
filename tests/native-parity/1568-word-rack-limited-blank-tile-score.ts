function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let counts: Int32Array = new Int32Array(4);
    for (let block: number = 0; (((block + 8) | 0) < n); (block = ((block + 9) | 0))) {
        let blanks: number = 0;
        let score: number = 0;
        let used: number = 0;
        for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
            (counts[i] = 0);
        }
        for (let i: number = 0; (i < 5); (i = ((i + 1) | 0))) {
            let rank: number = (((Math.abs(x[((block + i) | 0)]) | 0) % 5) | 0);
            if ((rank === 4)) {
                (blanks = ((blanks + 1) | 0));
            }
            else {
                (counts[rank] = ((counts[rank] + 1) | 0));
            }
        }
        for (let i: number = 5; (i < 9); (i = ((i + 1) | 0))) {
            let rank: number = ((x[((block + i) | 0)] & 3) | 0);
            if ((counts[rank] > 0)) {
                (counts[rank] = ((counts[rank] - 1) | 0));
                (score = ((score + ((1 + (Math.imul(rank, rank) | 0)) | 0)) | 0));
            }
            else {
                if ((blanks > 0)) {
                    (blanks = ((blanks - 1) | 0));
                    (used = ((used + 1) | 0));
                }
                else {
                    (score = ((-1) | 0));
                    break;
                }
            }
        }
        (hash = Mix(Mix(hash, score), used));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 9, 9, 9, 9]);
    let values: Int32Array = new Int32Array([0, 1, 2, 3, 4, 0, 1, 2, 3, 0, 1, 2, 3, 4, 0, 0, 3, 3, 4, 4, 0, 0, 0, 0, 0, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491025;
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
