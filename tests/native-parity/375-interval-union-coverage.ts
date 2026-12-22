function Run(data: Int32Array): bigint {
    let intervals: ([number, number])[] = Array.from({ length: 128 }, () => new ValueTuple());
    for (let i: number = 0; (i < intervals.length); (i = ((i + 1) | 0))) {
        let start: number = (((((data[i] << 2) | 0)) + (((i & 3) | 0))) | 0);
        (intervals[i] = ([start, ((((start + 1) | 0) + (((data[((i + 512) | 0)] & 15) | 0))) | 0)]).cloneValue());
    }
    intervals.sort((a, b) => a.CompareTo(b));
    let covered: number = 0;
    let end: number = 0;
    for (const interval of intervals) {
        if ((interval.End <= end)) {
            continue;
        }
        (covered = ((covered + ((interval.End - (Math.max(end, interval.Start) | 0)) | 0)) | 0));
        (end = interval.End);
    }
    return BigInt(covered);
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 269625;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 16); (rep = ((rep + 1) | 0))) {
        (data[(Math.imul(rep, 3) | 0)] = ((data[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(data))));
    }
    console.log(String(checksum));
    return;
}

main();
