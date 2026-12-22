import * as _dotnetCollections from "./support/collections.ts";

function CountInversions(values: Int32Array, scratch: Int32Array, start: number, end: number): bigint {
    if ((((end - start) | 0) < 2)) {
        return BigInt(0);
    }
    let middle: number = (((((start + end) | 0)) / 2) | 0);
    let count: bigint = BigInt.asIntN(64, (CountInversions(values, scratch, start, middle) + CountInversions(values, scratch, middle, end)));
    let left: number = start;
    let right: number = middle;
    for (let i: number = start; (i < end); (i = ((i + 1) | 0))) {
        if (((right === end) || (((left < middle) && (values[left] <= values[right]))))) {
            (scratch[i] = values[(left++)]);
        }
        else {
            (scratch[i] = values[(right++)]);
            (count = BigInt.asIntN(64, (count + BigInt(((middle - left) | 0)))));
        }
    }
    _dotnetCollections.copy(scratch, start, values, start, ((end - start) | 0));
    return count;
}

function Run(data: Int32Array): bigint {
    return CountInversions(data.slice(), new Int32Array(data.length), 0, data.length);
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 279691;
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
