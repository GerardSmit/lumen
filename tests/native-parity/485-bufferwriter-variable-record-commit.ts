import * as _dotnetMemory from "./support/memory.ts";

const DataLength: number = 2211;

const Repetitions: number = 64;

function Sum(bytes: Uint8Array): bigint {
    let result: number = (Math.imul((((2166136261 ^ (bytes.length >>> 0)) >>> 0)), 16777619) >>> 0);
    for (let i: number = 0; (i < bytes.length); (i = ((i + 1) | 0))) {
        (result = (Math.imul((((result ^ bytes[i]) >>> 0)), 16777619) >>> 0));
    }
    return BigInt(result);
}

function Run(data: Uint8Array, start: number): bigint {
    let writer: _dotnetMemory.ByteWriter = new _dotnetMemory.ByteWriter();
    for (let i: number = start; (((i + 32) | 0) <= data.length); (i = ((i + 32) | 0))) {
        let payloadLength: number = (((((data[i] & 15) | 0)) + 1) | 0);
        let output: Uint8Array = writer.GetSpan(33);
        (output[0] = (payloadLength & 255));
        output.subarray(1).set(data.subarray(((i + 1) | 0), (((i + 1) | 0) + payloadLength)));
        writer.Advance(((payloadLength + 1) | 0));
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
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < Repetitions); (i = ((i + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + Run(data, ((i & 31) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
