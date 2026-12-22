import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let occurrences: Map<number, number> = new Map<number, number>();
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        if ((i >= 41)) {
            let outgoing: number = data[((i - 41) | 0)];
            if ((occurrences.get(outgoing)! === 1)) {
                occurrences.delete(outgoing);
            }
            else {
                (occurrences.get(outgoing)! = ((occurrences.get(outgoing)! - 1) | 0));
            }
        }
        let count: number = 0;
        _dotnetCollections.tryGet(occurrences, data[i], { get value(): number { return count; }, set value(_reference1Value: number) { count = _reference1Value; } }, 0);
        occurrences.set(data[i], ((count + 1) | 0));
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), occurrences.size) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 263873;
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
