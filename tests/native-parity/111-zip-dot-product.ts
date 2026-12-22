function sum<T extends number | bigint>(source: Iterable<T>, zero: T, add: (a: T, b: T) => T): T { let total = zero; for (const item of source) total = add(total, item); return total; }

function* zip<A, B, R>(a: Iterable<A>, b: Iterable<B>, project: (first: A, second: B) => R): Iterable<R> {
    const right = b[Symbol.iterator]();
    try {
        for (const left of a) {
            const next = right.next();
            if (next.done) return;
            yield project(left, next.value);
        }
    } finally {
        right.return?.();
    }
}

function Run(a: Int32Array, b: Int32Array): bigint {
    return BigInt(sum(zip(a, b, (x: number, y: number) => ((Math.imul(x, y) | 0))), 0, (a: number, b: number) => ((a + b) | 0)));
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
    let state: number = 4395;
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
