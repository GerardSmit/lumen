import * as binary from "./support/binary.ts";

const DataLength: number = 4127;

const Repetitions: number = 96;

function Decode(encoded: number): number {
    return (((((encoded >> 1) | 0)) ^ ((-(((encoded & 1) | 0))) | 0)) | 0);
}

function Run(data: Uint8Array, start: number): bigint {
    let result: number = 2166136261;
    for (let i: number = start; (((i + 1) | 0) < data.length); (i = ((i + 2) | 0))) {
        let encoded: number = binary.view(data.subarray(i)).getUint16(0, true);
        (result = (Math.imul((((result ^ (Decode(encoded) >>> 0)) >>> 0)), 16777619) >>> 0));
    }
    return BigInt(result);
}

function main(): void {
    if ((((((Decode(0) !== 0) || (Decode(1) !== ((-1) | 0))) || (Decode(2) !== 1)) || (Decode(65534) !== 32767)) || (Decode(65535) !== ((-32768) | 0)))) {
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
