function* groupBy<T, K>(source: Iterable<T>, key: (item: T) => K): Iterable<T[] & { key: K }> {
    const groups = new Map<K, T[] & { key: K }>();
    for (const item of source) {
        const id = key(item);
        let group = groups.get(id);
        if (group === undefined) { group = Object.assign([] as T[], { key: id }); groups.set(id, group); }
        group.push(item);
    }
    yield* groups.values();
}

function Run(a: Int32Array): bigint {
    let hash: number = 2166136261;
    for (const group of groupBy(a, (x: number) => ((((Math.imul((((x & 31) | 0)), 1009) | 0) - 15000) | 0)))) {
        (hash = (Math.imul((((hash ^ (group.key >>> 0)) >>> 0)), 16777619) >>> 0));
        for (const value of group) {
            (hash = (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0));
        }
    }
    return BigInt(hash);
}

function Fill(values: Int32Array, state: { value: number }): void {
    for (let i: number = 0; (i < values.length); (i = ((i + 1) | 0))) {
        (state.value = (((Math.imul(state.value, 1664525) >>> 0) + 1013904223) >>> 0));
        (values[i] = (((((((state.value >>> 16) >>> 0)) & 511) >>> 0)) | 0));
    }
}

function main(): void {
    let a: Int32Array = new Int32Array(257);
    let state: number = 1987;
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
