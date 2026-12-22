function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let leader: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let live: number = ((x[i] & 15) | 0);
        let count: number = 0;
        let first: number = ((-1) | 0);
        for (let seat: number = 0; (seat < 4); (seat = ((seat + 1) | 0))) {
            let player: number = (((((leader + seat) | 0)) & 3) | 0);
            if (((((live & (((1 << player) | 0))) | 0)) !== 0)) {
                if ((count === 0)) {
                    (first = player);
                }
                (count = ((count + 1) | 0));
                (hash = Mix(hash, player));
            }
        }
        (hash = Mix(hash, count));
        if ((first >= 0)) {
            (leader = (((((first + 1) | 0)) & 3) | 0));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 3, 3]);
    let values: Int32Array = new Int32Array([0, 15, 15, 15, 4, 15, 1, 15, 8, 0, 15, 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490387;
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
