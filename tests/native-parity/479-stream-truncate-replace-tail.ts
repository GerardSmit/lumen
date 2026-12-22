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
    let stream: _dotnetMemory.MemoryStream = new _dotnetMemory.MemoryStream();
    stream.Write(data);
    let keep: number = ((((data.length / 2) | 0) + start) | 0);
    stream.SetLength(BigInt(keep));
    stream.Write(data.subarray(17, (17 + 91)));
    return Sum(stream.GetBuffer().subarray(0, (0 + (Number(BigInt.asUintN(32, stream.Length)) | 0))));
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
