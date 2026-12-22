import * as _dotnetCollections from "./support/collections.ts";

function Run(a: Int32Array, limit: number): bigint {
    let values: (number)[] = Array.from(a);
    let removed: number = _dotnetCollections.removeAll(values, (x: number) => ((x < limit)));
    let sum: bigint = BigInt(removed);
    for (let i: number = 0; (i < values.length); (i = ((i + 1) | 0))) {
        (sum = BigInt.asIntN(64, (sum + BigInt((Math.imul((((i + 1) | 0)), values[i]) | 0)))));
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
    let b: Int32Array = new Int32Array(173);
    let state: number = 7405;
    Fill(a, { get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
    Fill(b, { get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 64); (rep = ((rep + 1) | 0))) {
        (a[(Math.imul(rep, 3) | 0)] = ((a[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        let limit: number = ((value3: number) => { if ((value3 === 0)) return 0; if ((value3 === 1)) return 512; if (true) return b[rep]; throw new Error("Switch expression has no matching arm"); })((((rep & 3) | 0)));
        (a[0] = ((limit & 511) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(a, limit))));
    }
    console.log(String(checksum));
    return;
}

main();
