import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let earliest: Map<number, number> = new Map<number, number>([[0, ((-1) | 0)]]);
    let balance: number = 0;
    let best: number = 0;
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (balance = ((balance + (((((data[i] & 1) | 0)) === 0) ? ((-1) | 0) : 1)) | 0));
        let first: number = 0;
        if (_dotnetCollections.tryGet(earliest, balance, { get value(): number { return first; }, set value(_reference1Value: number) { first = _reference1Value; } }, 0)) {
            (best = (Math.max(best, ((i - first) | 0)) | 0));
        }
        else {
            earliest.set(balance, i);
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt(best))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 280410;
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
