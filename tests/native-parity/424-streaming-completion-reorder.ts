import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let complete: Map<number, number> = new Map<number, number>();
    for (let external: number = 0; (external < data.length); (external = ((external + 32) | 0))) {
        let next: number = 0;
        let stride: number = (((Math.imul((((data[external] & 15) | 0)), 2) | 0) + 1) | 0);
        let start: number = ((data[((external + 1) | 0)] & 31) | 0);
        for (let i: number = 0; (i < 32); (i = ((i + 1) | 0))) {
            let slot: number = (((((start + (Math.imul(i, stride) | 0)) | 0)) & 31) | 0);
            complete.set(slot, data[((external + slot) | 0)]);
            let value: number = 0;
            while (_dotnetCollections.tryGet(complete, next, { get value(): number { return value; }, set value(_reference1Value: number) { value = _reference1Value; } }, 0, true)) {
                (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((Math.imul((((((external + next) | 0) + 1) | 0)), (((value + 1) | 0))) | 0), (((i + 1) | 0))) | 0)))));
                (next = ((next + 1) | 0));
            }
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(complete.size, 17) | 0)))));
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 304856;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 4); (rep = ((rep + 1) | 0))) {
        (data[(Math.imul(rep, 3) | 0)] = ((data[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(data))));
    }
    console.log(String(checksum));
    return;
}

main();
