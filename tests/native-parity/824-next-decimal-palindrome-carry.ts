function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let value: number = (((Math.imul(101, (Math.abs(x[i]) | 0)) | 0) + (Math.abs(x[((i + 1) | 0)]) | 0)) | 0);
        let limit: number = 10;
        let place: number = 1;
        let odd: number = 1;
        while ((value >= limit)) {
            (limit = (Math.imul(limit, 10) | 0));
            (odd = ((1 - odd) | 0));
            if ((odd === 0)) {
                (place = (Math.imul(place, 10) | 0));
            }
        }
        let half: number = ((value / place) | 0);
        let result: number = 0;
        for (let attempt: number = 0; (attempt < 2); (attempt = ((attempt + 1) | 0))) {
            (result = half);
            let digits: number = ((odd !== 0) ? ((half / 10) | 0) : half);
            while ((digits !== 0)) {
                (result = (((Math.imul(10, result) | 0) + ((digits % 10) | 0)) | 0));
                (digits = ((digits / 10) | 0));
            }
            if ((result > value)) {
                break;
            }
            (half = ((half + 1) | 0));
            if (((Math.imul(half, place) | 0) >= limit)) {
                (result = ((limit + 1) | 0));
                break;
            }
        }
        (hash = Mix(hash, result));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 8, 4]);
    let values: Int32Array = new Int32Array([0, 0, 0, 9, 0, 11, 0, 99, 9, 0, 9, 10, 9, 9, 9, 90, 10, 10, 19, 7]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489737;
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
