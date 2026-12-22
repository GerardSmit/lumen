import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let window: (number)[] = [];
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        if ((i >= 33)) {
            window.splice(_dotnetCollections.binarySearch(window, data[((i - 33) | 0)]), 1);
        }
        let index: number = _dotnetCollections.binarySearch(window, data[i]);
        window.splice(((index < 0) ? ((~index) | 0) : index), 0, data[i]);
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), window[((window.length / 2) | 0)]) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 263154;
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
