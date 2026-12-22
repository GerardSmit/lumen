import * as _dotnetCollections from "./support/collections.ts";

function UpperBound(values: Int32Array, point: number): number {
    let first: number = 0;
    let last: number = values.length;
    while ((first < last)) {
        let middle: number = ((first + (((((last - first) | 0)) / 2) | 0)) | 0);
        if ((values[middle] <= point)) {
            (first = ((middle + 1) | 0));
        }
        else {
            (last = middle);
        }
    }
    return first;
}

function Run(data: Int32Array): bigint {
    let starts: Int32Array = new Int32Array(256);
    let ends: Int32Array = new Int32Array(256);
    for (let i: number = 0; (i < starts.length); (i = ((i + 1) | 0))) {
        (starts[i] = (Math.imul(data[i], 2) | 0));
        (ends[i] = ((((starts[i] + 1) | 0) + data[((i + 256) | 0)]) | 0));
    }
    starts.sort(_dotnetCollections.compare);
    ends.sort(_dotnetCollections.compare);
    let checksum: bigint = BigInt(0);
    for (let i: number = 512; (i < data.length); (i = ((i + 1) | 0))) {
        let point: number = (Math.imul(data[i], 3) | 0);
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i - 511) | 0)), (((UpperBound(starts, point) - UpperBound(ends, point)) | 0))) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 270344;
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
