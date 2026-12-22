import * as calendar from "./support/calendar.ts";

const Repetitions: number = 8192;

function Run(born: bigint, today: bigint): bigint {
    let age: number = ((calendar.year(today) - calendar.year(born)) | 0);
    return BigInt(((((calendar.addYears(born, age) > today) ? ((age - 1) | 0) : age)) >>> 0));
}

function Next(state: { value: number }): number {
    (state.value = ((state.value ^ ((state.value << 13) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value >>> 17) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value << 5) >>> 0)) >>> 0));
    return state.value;
}

function main(): void {
    let leapBirthday: bigint = calendar.date(2000, 2, 29);
    let yearEndBirthday: bigint = calendar.date(2000, 12, 31);
    if ((((((((Run(leapBirthday, calendar.date(2023, 2, 27)) !== BigInt(22)) || (Run(leapBirthday, calendar.date(2023, 2, 28)) !== BigInt(23))) || (Run(leapBirthday, calendar.date(2024, 2, 28)) !== BigInt(23))) || (Run(leapBirthday, calendar.date(2024, 2, 29)) !== BigInt(24))) || (Run(yearEndBirthday, calendar.date(2023, 12, 30)) !== BigInt(22))) || (Run(yearEndBirthday, calendar.date(2023, 12, 31)) !== BigInt(23))) || (Run(yearEndBirthday, calendar.date(2024, 1, 1)) !== BigInt(23)))) {
        throw new Error("Main returned " + 1);
    }
    let state: number = 2634237721;
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < Repetitions); (i = ((i + 1) | 0))) {
        let a: number = Next({ get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
        let b: number = Next({ get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
        let year: number = ((1601 + ((((a % 800) >>> 0)) | 0)) | 0);
        let born: bigint = calendar.date(((((year - 2) | 0) - (((((((a >>> 24) >>> 0)) % 28) >>> 0)) | 0)) | 0), ((1 + (((((((a >>> 8) >>> 0)) % 12) >>> 0)) | 0)) | 0), ((1 + (((((((a >>> 16) >>> 0)) % 28) >>> 0)) | 0)) | 0));
        let today: bigint = calendar.date(year, ((1 + ((((b % 12) >>> 0)) | 0)) | 0), ((1 + (((((((b >>> 16) >>> 0)) % 28) >>> 0)) | 0)) | 0));
        (checksum = BigInt.asUintN(64, (checksum + Run(born, today))));
    }
    console.log(String(checksum));
    return;
}

main();
