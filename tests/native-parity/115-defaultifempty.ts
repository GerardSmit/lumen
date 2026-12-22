function* defaultIfEmpty<T>(source: Iterable<T>, value: T): Iterable<T> { let found = false; for (const item of source) { found = true; yield item; } if (!found) yield value; }

function sum<T extends number | bigint>(source: Iterable<T>, zero: T, add: (a: T, b: T) => T): T { let total = zero; for (const item of source) total = add(total, item); return total; }

function* where<T>(source: Iterable<T>, test: (item: T, i: number) => boolean): Iterable<T> { let i = 0; for (const item of source) if (test(item, i++)) yield item; }

function Run(a: Int32Array, b: Int32Array): bigint {
    let sample: Int32Array = a.slice(0, 8);
    let sum: bigint = BigInt(0);
    for (let i: number = 0; (i < b.length); (i = ((i + 1) | 0))) {
        let threshold: number = b[i];
        (sum = BigInt.asIntN(64, (sum + BigInt((Math.imul((((i + 1) | 0)), sum(defaultIfEmpty(where(sample, (x: number) => ((x < threshold))), 512), 0, (a: number, b: number) => ((a + b) | 0))) | 0)))));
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
    let state: number = 5599;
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
