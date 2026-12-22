import * as _dotnetCollections from "./support/collections.ts";

function Run(a: Int32Array): bigint {
    let queue: (number)[] = Array.from(a);
    let sum: bigint = BigInt(0);
    let index: number = 0;
    let item: number = 0;
    while (_dotnetCollections.tryTake(queue, { get value(): number { return item; }, set value(_reference1Value: number) { item = _reference1Value; } }, 0, true, true)) {
        (sum = BigInt.asIntN(64, (sum + BigInt((Math.imul((index = ((index + 1) | 0)), item) | 0)))));
        if ((item >= 384)) {
            queue.push(((item & 127) | 0));
        }
    }
    return sum;
}

function Fill(values: Int32Array, state: { value: number }): void {
    for (let i: number = 0; (i < values.length); (i = ((i + 1) | 0))) {
        (state.value = (((Math.imul(state.value, 1664525) >>> 0) + 1013904223) >>> 0));
        (values[i] = (((((((state.value >>> 16) >>> 0)) & 511) >>> 0)) | 0));
    }
}

function main(): void {
    let a: Int32Array = new Int32Array(257);
    let state: number = 8308;
    Fill(a, { get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 64); (rep = ((rep + 1) | 0))) {
        (a[(Math.imul(rep, 3) | 0)] = ((a[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(a))));
    }
    console.log(String(checksum));
    return;
}

main();
