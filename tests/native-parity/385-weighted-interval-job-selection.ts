import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let ends: Int32Array = new Int32Array(data.length);
    let scores: Int32Array = new Int32Array(((data.length + 1) | 0));
    for (let i: number = 0; (i < ends.length); (i = ((i + 1) | 0))) {
        (ends[i] = (Math.imul((((i + 1) | 0)), 4) | 0));
    }
    for (let i: number = 0; (i < ends.length); (i = ((i + 1) | 0))) {
        let start: number = ((((ends[i] - 1) | 0) - (((data[i] & 31) | 0))) | 0);
        let predecessor: number = _dotnetCollections.binarySearch(ends, start, 0, i);
        if ((predecessor < 0)) {
            (predecessor = ((((~predecessor) | 0) - 1) | 0));
        }
        let include: number = ((((scores[((predecessor + 1) | 0)] + 1) | 0) + (((data[i] >> 2) | 0))) | 0);
        (scores[((i + 1) | 0)] = (Math.max(scores[i], include) | 0));
    }
    return BigInt(scores[scores.length - 1]);
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 276815;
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
