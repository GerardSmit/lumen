import * as calendar from "./support/calendar.ts";

const Repetitions: number = 8192;

function Run(year: number, month: number, day: number): bigint {
    let date: bigint = calendar.date(year, month, day);
    return BigInt((((((Math.imul(100, calendar.isoYear(date)) | 0) + calendar.isoWeek(date)) | 0)) >>> 0));
}

function Next(state: { value: number }): number {
    (state.value = ((state.value ^ ((state.value << 13) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value >>> 17) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value << 5) >>> 0)) >>> 0));
    return state.value;
}

function main(): void {
    if ((((Run(2018, 12, 31) !== BigInt(201901)) || (Run(2021, 1, 1) !== BigInt(202053))) || (Run(2021, 1, 4) !== BigInt(202101)))) {
        throw new Error("Main returned " + 1);
    }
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
