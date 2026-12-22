import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let readingTimes: Int32Array = new Int32Array(512);
    let readingTime: number = 0;
    for (let i: number = 0; (i < readingTimes.length); (i = ((i + 1) | 0))) {
        (readingTime = ((readingTime + ((1 + (((data[i] & 7) | 0))) | 0)) | 0));
        (readingTimes[i] = readingTime);
    }
    let queryTime: number = 0;
    let checksum: bigint = BigInt(0);
    for (let i: number = 512; (i < data.length); (i = ((i + 1) | 0))) {
        (queryTime = ((queryTime + ((1 + (((data[i] & 7) | 0))) | 0)) | 0));
        let slot: number = _dotnetCollections.binarySearch(readingTimes, queryTime);
        if ((slot < 0)) {
            (slot = ((((~slot) | 0) - 1) | 0));
        }
        if ((slot >= 0)) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((i - 511) | 0)))) * BigInt((BigInt(((((queryTime - readingTimes[slot]) | 0) + 1) | 0)))))) * BigInt(data[slot]))))));
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 273939;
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
