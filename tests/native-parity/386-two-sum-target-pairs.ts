import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let seen: Map<number, number> = new Map<number, number>();
    let checksum: bigint = BigInt(0);
    for (let right: number = 0; (right < data.length); (right = ((right + 1) | 0))) {
        let value: number = data[right];
        let left: number = 0;
        if (_dotnetCollections.tryGet(seen, ((253 - value) | 0), { get value(): number { return left; }, set value(_reference1Value: number) { left = _reference1Value; } }, 0)) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((left + 1) | 0)), (((right + 1) | 0))) | 0)))));
        }
        (!seen.has(value) && (seen.set(value, right), true));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 277534;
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
