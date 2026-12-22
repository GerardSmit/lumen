import * as _dotnetMemory from "./support/memory.ts";

const DataLength: number = 2211;

const Repetitions: number = 64;

function Run(data: Uint8Array, start: number): bigint {
    let stream: _dotnetMemory.MemoryStream = new _dotnetMemory.MemoryStream(data, false);
    stream.Seek(BigInt(((-32) | 0)), 2);
    let result: bigint = BigInt(0);
    for (let i: number = 0; (i < 16); (i = ((i + 1) | 0))) {
        let offset: number = ((stream.ReadByte() + (((stream.ReadByte() << 8) | 0))) | 0);
        let next: bigint = stream.Position;
        stream.Seek(BigInt((((((offset + start) | 0)) % (((data.length - 33) | 0))) | 0)), 0);
        (result = BigInt.asUintN(64, (result + BigInt((Math.imul((stream.ReadByte() >>> 0), ((((i + 1) | 0)) >>> 0)) >>> 0)))));
        (stream.Position = next);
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
