function* distinctBy<T, K>(source: Iterable<T>, key: (item: T) => K): Iterable<T> {
    const seen = new Set<K>();
    for (const item of source) {
        const id = key(item);
        if (!seen.has(id)) { seen.add(id); yield item; }
    }
}

function Run(a: Int32Array): bigint {
    let index: number = 0;
    let sum: bigint = BigInt(0);
    for (const value of distinctBy(a, (x: number) => (((x & 63) | 0)))) {
        (sum = BigInt.asIntN(64, (sum + BigInt((Math.imul(value, (index = ((index + 1) | 0))) | 0)))));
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
    let state: number = 2890;
    Fill(a, { get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 64); (rep = ((rep + 1) | 0))) {
        (a[(Math.imul(rep, 3) | 0)] = ((a[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(a))));
    }
    console.log(String(checksum));
    return;
}

main();
