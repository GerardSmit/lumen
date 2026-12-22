import * as binary from "./support/binary.ts";

const DataLength: number = 4127;

const Repetitions: number = 96;

function Run(data: Uint8Array, start: number): bigint {
    let result: bigint = BigInt(0);
    let record: Uint8Array = new Uint8Array(6);
    for (let i: number = start; (((i + 4) | 0) <= data.length); (i = ((i + 4) | 0))) {
        let value: number = ((((((((data[i] << 16) | 0) | ((data[((i + 1) | 0)] << 8) | 0)) | 0) | data[((i + 2) | 0)]) | 0)) >>> 0);
        binary.view(record).setUint32(0, value, true);
        binary.view(record.subarray(4)).setUint16(0, ((((i + data[((i + 3) | 0)]) | 0)) & 65535), true);
        for (let j: number = 0; (j < record.length); (j = ((j + 1) | 0))) {
            (result = BigInt.asUintN(64, (result + BigInt((Math.imul(((((j + 1) | 0)) >>> 0), record[j]) >>> 0)))));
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
