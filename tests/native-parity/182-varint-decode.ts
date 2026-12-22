import * as _dotnetMemory from "./support/memory.ts";

const DataLength: number = 4127;

const Repetitions: number = 96;

function Run(data: Uint8Array, start: number): bigint {
    let result: bigint = BigInt(0);
    let stream: _dotnetMemory.MemoryStream = new _dotnetMemory.MemoryStream(data, start, ((data.length - start) | 0), false);
    let reader: _dotnetMemory.BinaryReader = new _dotnetMemory.BinaryReader(stream);
    while ((stream.Position < stream.Length)) {
        (result = BigInt.asUintN(64, (result + BigInt((reader.Read7BitEncodedInt() >>> 0)))));
    }
    return result;
}

function main(): void {
    let data: Uint8Array = new Uint8Array(DataLength);
    let state: number = 2060018641;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) & 255));
        if ((((((i & 3) | 0)) === 3) || (i === ((data.length - 1) | 0)))) {
            (data[i] = ((data[i] & 127) & 255));
        }
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + Run(data, ((rep & 31) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
