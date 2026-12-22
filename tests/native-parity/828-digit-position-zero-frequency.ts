function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let limit: number = (((Math.imul(101, (Math.abs(x[i]) | 0)) | 0) + (Math.abs(x[((i + 1) | 0)]) | 0)) | 0);
        let count: number = 0;
        for (let place: number = 1; (place <= limit); (place = (Math.imul(place, 10) | 0))) {
            let high: number = ((limit / ((Math.imul(place, 10) | 0))) | 0);
            if ((high === 0)) {
                break;
            }
            let current: number = ((((limit / place) | 0) % 10) | 0);
            (count = ((count + (Math.imul((((high - 1) | 0)), place) | 0)) | 0));
            (count = ((count + ((current === 0) ? ((((limit % place) | 0) + 1) | 0) : place)) | 0));
        }
        (hash = Mix(hash, count));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 2, 2]);
    let values: Int32Array = new Int32Array([0, 9, 0, 10, 1, 0, 0, 0, 4, 0, 10, 9]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489741;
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
