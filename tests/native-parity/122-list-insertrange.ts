function Run(a: Int32Array, b: Int32Array, offset: number): bigint {
    let values: (number)[] = Array.from(a);
    values.splice(offset, 0, ...b);
    let sum: bigint = BigInt(0);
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
    let state: number = 7706;
    Fill(a, { get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
    Fill(b, { get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 64); (rep = ((rep + 1) | 0))) {
        (a[(Math.imul(rep, 3) | 0)] = ((a[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        let offset: number = ((value3: number) => { if ((value3 === 0)) return 0; if ((value3 === 1)) return ((a.length - 1) | 0); if ((value3 === 2)) return a.length; if (true) return ((b[rep] % (((a.length + 1) | 0))) | 0); throw new Error("Switch expression has no matching arm"); })((((rep % 4) | 0)));
        (checksum = BigInt.asIntN(64, (checksum + Run(a, b, offset))));
    }
    console.log(String(checksum));
    return;
}

main();
