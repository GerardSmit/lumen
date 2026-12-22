function* skipWhile<T>(source: Iterable<T>, test: (item: T) => boolean): Iterable<T> { let skipping = true; for (const item of source) { if (skipping && test(item)) continue; skipping = false; yield item; } }

function sum<T extends number | bigint>(source: Iterable<T>, zero: T, add: (a: T, b: T) => T): T { let total = zero; for (const item of source) total = add(total, item); return total; }

function* takeWhile<T>(source: Iterable<T>, test: (item: T) => boolean): Iterable<T> { for (const item of source) { if (!test(item)) return; yield item; } }

function Run(a: Int32Array, b: Int32Array): bigint {
    let sum: bigint = BigInt(0);
    for (let i: number = 0; (i < b.length); (i = ((i + 1) | 0))) {
        let threshold: number = b[i];
        (sum = BigInt.asIntN(64, (sum + BigInt((Math.imul((((i + 1) | 0)), sum(takeWhile(skipWhile(a, (x: number) => ((x < threshold))), (x: number) => ((x >= threshold))), 0, (a: number, b: number) => ((a + b) | 0))) | 0)))));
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
    let state: number = 6502;
    Fill(a, { get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
    Fill(b, { get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
    (b[0] = 0);
    (b[1] = 512);
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 64); (rep = ((rep + 1) | 0))) {
        (a[(Math.imul(rep, 3) | 0)] = ((a[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(a, b))));
    }
    console.log(String(checksum));
    return;
}

main();
