import * as binary from "./support/binary.ts";

const DataLength: number = 4127;

const Repetitions: number = 96;

function Run(data: Uint8Array, start: number): bigint {
    let result: number = 2166136261;
    for (let i: number = start; (((i + 8) | 0) <= data.length); (i = ((i + 8) | 0))) {
        let address: number = binary.view(data.subarray(i)).getUint32(0, false);
        let port: number = binary.view(data.subarray((((i + 4) | 0)))).getUint16(0, false);
        (result = (Math.imul((((result ^ address) >>> 0)), 16777619) >>> 0));
        (result = (Math.imul((((result ^ port) >>> 0)), 16777619) >>> 0));
        (result = (Math.imul((((result ^ data[((i + 6) | 0)]) >>> 0)), 16777619) >>> 0));
        (result = (Math.imul((((result ^ data[((i + 7) | 0)]) >>> 0)), 16777619) >>> 0));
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
