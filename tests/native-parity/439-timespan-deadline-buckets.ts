import * as calendar from "./support/calendar.ts";

const Repetitions: number = 8192;

function Run(year: number, month: number, day: number): bigint {
    let delay: bigint = BigInt(Math.trunc(BigInt((((Math.imul(year, day) | 0) + month) | 0)) * 10000));
    let quantum: bigint = BigInt(Math.trunc(BigInt(17) * 10000));
    let slots: bigint = BigInt.asIntN(64, ((BigInt.asIntN(64, (BigInt.asIntN(64, (delay + quantum)) - BigInt(1)))) / quantum));
    return BigInt.asUintN(64, slots);
}

function Next(state: { value: number }): number {
    (state.value = ((state.value ^ ((state.value << 13) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value >>> 17) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value << 5) >>> 0)) >>> 0));
    return state.value;
}

function main(): void {
    let state: number = 2634237721;
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < Repetitions); (i = ((i + 1) | 0))) {
        let a: number = Next({ get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
        let b: number = Next({ get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
        (checksum = BigInt.asUintN(64, (checksum + Run(((1601 + ((((a % 800) >>> 0)) | 0)) | 0), ((1 + ((((b % 12) >>> 0)) | 0)) | 0), ((1 + (((((((b >>> 16) >>> 0)) % 28) >>> 0)) | 0)) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
