import * as _dotnetCollections from "./support/collections.ts";

function Run(a: Int32Array): bigint {
    let stack: (number)[] = [];
    for (const value of a) {
        let key: number = ((value & 7) | 0);
        let top: number = 0;
        if ((_dotnetCollections.tryTake(stack, { get value(): number { return top; }, set value(_reference1Value: number) { top = _reference1Value; } }, 0, false, false) && (top === key))) {
            stack.pop()!;
        }
        else {
            stack.push(key);
        }
    }
    let sum: bigint = BigInt(0);
    let index: number = 0;
    let value: number = 0;
    while (_dotnetCollections.tryTake(stack, { get value(): number { return value; }, set value(_reference2Value: number) { value = _reference2Value; } }, 0, false, true)) {
        (sum = BigInt.asIntN(64, (sum + BigInt((Math.imul((index = ((index + 1) | 0)), value) | 0)))));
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
    let state: number = 8007;
    Fill(a, { get value(): number { return state; }, set value(_reference3Value: number) { state = _reference3Value; } });
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 64); (rep = ((rep + 1) | 0))) {
        (a[(Math.imul(rep, 3) | 0)] = ((a[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(a))));
    }
    console.log(String(checksum));
    return;
}

main();
