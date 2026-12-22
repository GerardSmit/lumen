function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let firstEnd: number = 0;
    let secondEnd: number = 0;
    let first: number = ((-1) | 0);
    let second: number = ((-1) | 0);
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let start: number = ((i / 2) | 0);
        let end: number = ((((start + 1) | 0) + ((((Math.abs(x[i]) | 0) & 7) | 0))) | 0);
        let assigned: number = ((-1) | 0);
        let evicted: number = ((-1) | 0);
        if (((firstEnd <= start) || ((((secondEnd > start) && (firstEnd >= secondEnd)) && (firstEnd > end))))) {
            if ((firstEnd > start)) {
                (evicted = first);
            }
            (firstEnd = end);
            (first = i);
            (assigned = 0);
        }
        else {
            if (((secondEnd <= start) || (((secondEnd > firstEnd) && (secondEnd > end))))) {
                if ((secondEnd > start)) {
                    (evicted = second);
                }
                (secondEnd = end);
                (second = i);
                (assigned = 1);
            }
        }
        (hash = Mix(Mix(hash, assigned), evicted));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 5, 4, 4, 4]);
    let values: Int32Array = new Int32Array([0, 0, 7, 0, 1, 1, 7, 7, 0, 0, 7, 4, 0, 0, 0, 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491066;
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
