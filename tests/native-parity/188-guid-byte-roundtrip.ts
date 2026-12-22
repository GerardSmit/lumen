import * as binary from "./support/binary.ts";

const DataLength: number = 4127;

const Repetitions: number = 96;

function Run(data: Uint8Array, start: number): bigint {
    let result: number = 2166136261;
    let written: Uint8Array = new Uint8Array(16);
    for (let i: number = start; (((i + 16) | 0) <= data.length); (i = ((i + 16) | 0))) {
        let id: binary.Guid = new binary.Guid(data.subarray(i, (i + 16)), true);
        if ((!id.TryWriteBytes(written))) {
            throw new Error();
        }
        for (const value of written) {
            (result = (Math.imul((((result ^ value) >>> 0)), 16777619) >>> 0));
        }
    }
    return BigInt(result);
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
