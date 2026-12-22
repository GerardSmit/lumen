import * as calendar from "./support/calendar.ts";

const Repetitions: number = 8192;

const Destination: bigint = BigInt(Math.trunc(BigInt(330) * 600000000));

function Run(year: number, month: number, day: number): bigint {
    let hour: number = (((Math.imul(day, 7) | 0) % 24) | 0);
    let minute: number = (((Math.imul(month, 5) | 0) % 60) | 0);
    let time: calendar.OffsetTime = calendar.offsetTime(year, month, day, hour, minute, 0, BigInt(Math.trunc(((((day % 25) | 0) - 12) | 0) * 36000000000)));
    let converted: bigint = calendar.changeOffset(time, Destination).local;
    let dayOffset: number = Number(((calendar.datePart(converted) - calendar.datePart(time.local))) / 864000000000n);
    return BigInt((((((((Math.imul((((dayOffset + 1) | 0)), 1440) | 0) + (Math.imul(calendar.hour(converted), 60) | 0)) | 0) + calendar.minute(converted)) | 0)) >>> 0));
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
