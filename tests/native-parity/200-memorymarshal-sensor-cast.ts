import * as binary from "./support/binary.ts";

const DataLength: number = 4127;

const Repetitions: number = 96;

function Run(data: Uint8Array, start: number): bigint {
    let result: bigint = BigInt(0);
    let accepted: number = 0;
    let readings: Int16Array = binary.castSpan(data.subarray(start), Int16Array);
    for (const reading of readings) {
        if (((value1: number) => ((value1 >= ((-4096) | 0)) && (value1 <= 4096)))(reading)) {
            (result = BigInt.asUintN(64, (result + BigInt(((((4096 - reading) | 0)) >>> 0)))));
            (accepted = ((accepted + 1) >>> 0));
        }
    }
    return BigInt.asUintN(64, ((BigInt.asUintN(64, (result << BigInt(32 & 63)))) | BigInt(accepted)));
}

function main(): void {
    let endpoints: Uint8Array = new Uint8Array([255, 239, 0, 240, 1, 240, 255, 15, 0, 16, 1, 16]);
    if ((Run(endpoints, 0) !== (BigInt.asUintN(64, ((BigInt.asUintN(64, (16384n << BigInt(32 & 63)))) | BigInt(4)))))) {
        throw new Error("Main returned " + 1);
    }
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
