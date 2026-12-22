function Run(a: Int32Array, b: Int32Array): bigint {
    let original: (number)[] = Array.from(a);
    let current: (number)[] = original;
    for (let i: number = 0; (i < 16); (i = ((i + 1) | 0))) {
        (current = current.with(((b[i] % a.length) | 0), b[((16 + i) | 0)]));
    }
    let snapshot: (number)[] = current;
    for (let i: number = 0; (i < 16); (i = ((i + 1) | 0))) {
        (current = current.with(((b[i] % a.length) | 0), b[((32 + i) | 0)]));
    }
    let sum: bigint = BigInt(0);
    for (let i: number = 0; (i < 16); (i = ((i + 1) | 0))) {
        let index: number = ((b[i] % a.length) | 0);
        (sum = BigInt.asIntN(64, (sum + BigInt((Math.imul((((i + 1) | 0)), (((((original[index] + (Math.imul(3, snapshot[index]) | 0)) | 0) + (Math.imul(5, current[index]) | 0)) | 0))) | 0)))));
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
    let state: number = 5900;
    Fill(a, { get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
    Fill(b, { get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 64); (rep = ((rep + 1) | 0))) {
        (a[(Math.imul(rep, 3) | 0)] = ((a[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(a, b))));
    }
    console.log(String(checksum));
    return;
}

main();
