function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let start: number = (Math.min(x[i], x[((i + 1) | 0)]) | 0);
        let end: number = (Math.max(x[i], x[((i + 1) | 0)]) | 0);
        let first: number = ((start >= 0) ? ((start / 8) | 0) : ((-((((((((-start) | 0) + 7) | 0)) / 8) | 0))) | 0));
        let last: number = ((end >= 0) ? ((end / 8) | 0) : ((-((((((((-end) | 0) + 7) | 0)) / 8) | 0))) | 0));
        let overlap: number = 0;
        for (let day: number = first; (day <= last); (day = ((day + 1) | 0))) {
            let weekday: number = (((((((day % 7) | 0) + 7) | 0)) % 7) | 0);
            if ((weekday < 5)) {
                (overlap = ((overlap + (Math.max(0, (((Math.min(end, (((Math.imul(day, 8) | 0) + 6) | 0)) | 0) - (Math.max(start, (((Math.imul(day, 8) | 0) + 2) | 0)) | 0)) | 0)) | 0)) | 0));
            }
        }
        (hash = Mix(hash, ((x[i] <= x[((i + 1) | 0)]) ? overlap : ((-overlap) | 0))));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 2, 2]);
    let values: Int32Array = new Int32Array([1, 8, 6, 8, 0, ((-16) | 0), 39, 59, 29, 7, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491051;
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
