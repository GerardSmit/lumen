import * as _dotnetMemory from "./support/memory.ts";

const DataLength: number = 2211;

const Repetitions: number = 64;

function Run(data: Uint8Array, start: number): bigint {
    let stream: _dotnetMemory.MemoryStream = new _dotnetMemory.MemoryStream(data, start, ((data.length - start) | 0), false);
    let result: bigint = BigInt(0);
    while ((BigInt.asIntN(64, (stream.Length - stream.Position)) >= BigInt(9))) {
        let header: number = stream.ReadByte();
        let size: number = (((((header & 7) | 0)) + 1) | 0);
        if (((((header & 128) | 0)) !== 0)) {
            stream.Seek(BigInt(size), 1);
        }
        else {
            (result = BigInt.asUintN(64, (result + BigInt((stream.ReadByte() >>> 0)))));
            stream.Seek(BigInt(((size - 1) | 0)), 1);
        }
    }
    return result;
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
