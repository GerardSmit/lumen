import * as calendar from "./support/calendar.ts";

const Repetitions: number = 8192;

function Run(hour: number, minute: number): bigint {
    let time: bigint = (BigInt(hour * 60 + minute) * 600000000n);
    return BigInt((calendar.timeBetween(time, (BigInt(20 * 60 + 0) * 600000000n), (BigInt(3 * 60 + 30) * 600000000n)) ? (((((((Math.imul(calendar.hour(time), 60) | 0) + calendar.minute(time)) | 0) + 1) | 0)) >>> 0) : 0));
}

function Next(state: { value: number }): number {
    (state.value = ((state.value ^ ((state.value << 13) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value >>> 17) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value << 5) >>> 0)) >>> 0));
    return state.value;
}

function main(): void {
    if (((((Run(19, 59) !== BigInt(0)) || (Run(20, 0) !== BigInt(1201))) || (Run(3, 29) !== BigInt(210))) || (Run(3, 30) !== BigInt(0)))) {
        throw new Error("Main returned " + 1);
    }
    let state: number = 2634237721;
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < Repetitions); (i = ((i + 1) | 0))) {
        Next({ get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
        let b: number = Next({ get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
        (checksum = BigInt.asUintN(64, (checksum + Run((((((1 + (((((((b >>> 16) >>> 0)) % 28) >>> 0)) | 0)) | 0)) % 24) | 0), (Math.imul((((1 + ((((b % 12) >>> 0)) | 0)) | 0)), 4) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
