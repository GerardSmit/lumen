import * as calendar from "./support/calendar.ts";

const Repetitions: number = 8192;

function Run(year: number, month: number, day: number, hour: number, minute: number, second: number, offset: number): bigint {
    let local: calendar.OffsetTime = calendar.offsetTime(year, month, day, hour, minute, second, BigInt(Math.trunc(BigInt(offset) * 600000000)));
    return calendar.unixSeconds(local);
}

function Next(state: { value: number }): number {
    (state.value = ((state.value ^ ((state.value << 13) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value >>> 17) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value << 5) >>> 0)) >>> 0));
    return state.value;
}

function Mix(hash: number, word: number): number {
    let combined: number = ((hash ^ word) >>> 0);
    return (Math.imul(((((((combined << 7) >>> 0)) | (((combined >>> 25) >>> 0))) >>> 0)), 16777619) >>> 0);
}

function main(): void {
    if ((((Run(1970, 1, 1, 0, 59, 59, 60) !== BigInt(((-1) | 0))) || (Run(1970, 1, 1, 0, 0, 0, 0) !== BigInt(0))) || (Run(1969, 12, 31, 23, 0, 1, ((-60) | 0)) !== BigInt(1)))) {
        throw new Error("Main returned " + 1);
    }
    let state: number = 2634237721;
    let checksum: number = 2166136261;
    for (let i: number = 0; (i < Repetitions); (i = ((i + 1) | 0))) {
        let a: number = Next({ get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
        let b: number = Next({ get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
        let month: number = ((1 + ((((b % 12) >>> 0)) | 0)) | 0);
        let day: number = ((1 + (((((((b >>> 16) >>> 0)) % 28) >>> 0)) | 0)) | 0);
        let bits: bigint = BigInt.asUintN(64, Run(((1601 + ((((a % 800) >>> 0)) | 0)) | 0), month, day, ((day % 24) | 0), 15, month, (Math.imul((((((day % 13) | 0) - 6) | 0)), 30) | 0)));
        (checksum = Mix(checksum, (Number(BigInt.asUintN(32, (BigInt.asUintN(64, (bits >> BigInt(32 & 63)))))) >>> 0)));
        (checksum = Mix(checksum, (Number(BigInt.asUintN(32, bits)) >>> 0)));
    }
    console.log(String(checksum));
    return;
}

main();
