import * as binary from "./support/binary.ts";

function roundEven(n: number): number {
    const whole = Math.floor(n);
    return n - whole === 0.5 ? (whole % 2 === 0 ? whole : whole + 1) : Math.round(n);
}

const DataLength: number = 4127;

const Repetitions: number = 96;

function Run(data: Uint8Array, start: number): bigint {
    let result: bigint = BigInt(0);
    for (let i: number = start; (((i + 2) | 0) <= data.length); (i = ((i + 2) | 0))) {
        let bits: number = binary.view(data.subarray(i)).getUint16(0, true);
        let sample: number = Math.fround(binary.halfToNumber(bits));
        if (Number.isFinite(sample)) {
            (result = BigInt.asUintN(64, (result + BigInt((Math.fround(roundEven(Math.fround((Math.fround(Math.abs(sample)) * Math.fround(256))))) >>> 0)))));
        }
    }
    return result;
}

function main(): void {
    let data: Uint8Array = new Uint8Array(DataLength);
    let state: number = 2060018641;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) & 255));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + Run(data, ((rep & 31) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
