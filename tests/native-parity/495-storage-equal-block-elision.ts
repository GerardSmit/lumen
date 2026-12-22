import * as binary from "./support/binary.ts";

import * as _dotnetMemory from "./support/memory.ts";

const DataLength: number = 2211;

const Repetitions: number = 64;

function Sum(bytes: Uint8Array): bigint {
    let result: number = 2166136261;
    for (let i: number = 0; (i < bytes.length); (i = ((i + 1) | 0))) {
        (result = (Math.imul((((result ^ bytes[i]) >>> 0)), 16777619) >>> 0));
    }
    return BigInt(result);
}

function Run(data: Uint8Array, start: number): bigint {
    let blocks: number = (((((data.length - start) | 0)) / 17) | 0);
    let writer: _dotnetMemory.ByteWriter = new _dotnetMemory.ByteWriter();
    let previous: Uint8Array = null!;
    for (let i: number = 0; (i < blocks); (i = ((i + 1) | 0))) {
        let record: Uint8Array = data.subarray(((start + (Math.imul(i, 17) | 0)) | 0), (((start + (Math.imul(i, 17) | 0)) | 0) + 16));
        if ((((((data[((((start + (Math.imul(i, 17) | 0)) | 0) + 16) | 0)] & 3) | 0)) === 0) && (!(previous.length === 0)))) {
            (record = previous);
        }
        if ((!binary.arrayEqual(record, previous))) {
            writer.Write(record);
        }
        (previous = record);
    }
    return Sum(writer.WrittenSpan);
}

function main(): void {
    let state: number = 2634237721;
    let data: Uint8Array = new Uint8Array(DataLength);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) & 255));
    }
    data.subarray(17, (17 + 16)).set(data.subarray(0, (0 + 16)));
    (data[33] = ((data[33] | 1) & 255));
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < Repetitions); (i = ((i + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + Run(data, ((i & 31) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
