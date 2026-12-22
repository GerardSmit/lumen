import * as binary from "./support/binary.ts";

function* take<T>(source: Iterable<T>, count: number): Iterable<T> { if (count > 0) for (const item of source) { yield item; if (--count === 0) return; } }

const Repetitions: number = 8192;

function* Debits(remaining: number, limit: number): Iterable<number> {
    while (((remaining !== 0) && (limit !== 0))) {
        let debit: number = (Math.min(remaining, limit) >>> 0);
        yield debit;
        (remaining = ((remaining - debit) >>> 0));
        (limit = ((limit / 2) >>> 0));
    }
}

function Run(a: number, b: number): bigint {
    let result: number = 2166136261;
    let remaining: number = ((a & 65535) >>> 0);
    let step: number = 0;
    for (const debit of take(Debits(remaining, (((((b & 255) >>> 0)) + 1) >>> 0)), (((((((b >>> 8) >>> 0)) & 15) >>> 0)) | 0))) {
        (remaining = ((remaining - debit) >>> 0));
        (result = (Math.imul((((result ^ (step = ((step + 1) >>> 0))) >>> 0)), 16777619) >>> 0));
        (result = (Math.imul((((result ^ debit) >>> 0)), 16777619) >>> 0));
        (result = (Math.imul((((result ^ remaining) >>> 0)), 16777619) >>> 0));
    }
    return BigInt(result);
}

function Next(state: { value: number }): number {
    (state.value = ((state.value ^ ((state.value << 13) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value >>> 17) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value << 5) >>> 0)) >>> 0));
    return state.value;
}

function main(): void {
    if (((!binary.arrayEqual(Array.from(Debits(7, 6)), Array.from(new Uint32Array([6, 1])))) || (!binary.arrayEqual(Array.from(take(Debits(7, 6), 1)), Array.from(new Uint32Array([6])))))) {
        throw new Error("Main returned " + 1);
    }
    let state: number = 2634237721;
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < Repetitions); (i = ((i + 1) | 0))) {
        let a: number = Next({ get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
        let b: number = Next({ get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
        (checksum = BigInt.asUintN(64, (checksum + Run(a, b))));
    }
    console.log(String(checksum));
    return;
}

main();
