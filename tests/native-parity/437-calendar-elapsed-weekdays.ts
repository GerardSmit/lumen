import * as calendar from "./support/calendar.ts";

const Repetitions: number = 8192;

function Run(year: number, month: number, day: number): bigint {
    let first: bigint = calendar.date(year, month, day);
    let width: number = ((32 + day) | 0);
    let workdays: bigint = BigInt(0);
    for (let i: number = 0; (i < width); (i = ((i + 1) | 0))) {
        if (((value1: number) => !(((value1 === 6) || (value1 === 0))))(calendar.dayOfWeek(calendar.addDays(first, i)))) {
            (workdays = BigInt.asUintN(64, (workdays + 1n)));
        }
    }
    return workdays;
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
        let a: number = Next({ get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
        let b: number = Next({ get value(): number { return state; }, set value(_reference3Value: number) { state = _reference3Value; } });
        (checksum = BigInt.asUintN(64, (checksum + Run(((1601 + ((((a % 800) >>> 0)) | 0)) | 0), ((1 + ((((b % 12) >>> 0)) | 0)) | 0), ((1 + (((((((b >>> 16) >>> 0)) % 28) >>> 0)) | 0)) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
