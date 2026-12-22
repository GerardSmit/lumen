import * as binary from "./support/binary.ts";

import * as _dotnetMemory from "./support/memory.ts";

const DataLength: number = 196608;

const Repetitions: number = 96;

function Run(data: Uint8Array, start: number): bigint {
    let result: number = 2166136261;
    let stream: _dotnetMemory.MemoryStream = new _dotnetMemory.MemoryStream();
    stream.SetLength(BigInt(4));
    (stream.Position = BigInt(4));
    for (let i: number = start; (i < data.length); (i = ((i + 1) | 0))) {
        if ((data[i] >= 128)) {
            stream.WriteByte(data[i]);
        }
    }
    let payloadLength: number = (((Number(BigInt.asUintN(32, stream.Length)) | 0) - 4) | 0);
    let header: Uint8Array = new Uint8Array(4);
    binary.view(header).setInt32(0, payloadLength, true);
    stream.Seek(BigInt(0), 0);
    stream.Write(header);
    let frame: Uint8Array = stream.GetBuffer();
    for (let i: number = 0; (BigInt(i) < stream.Length); (i = ((i + 1) | 0))) {
        (result = (Math.imul((((result ^ frame[i]) >>> 0)), 16777619) >>> 0));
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
        let length: number = (((((rep & 1) | 0)) === 0) ? ((DataLength / 2) | 0) : DataLength);
        (checksum = BigInt.asUintN(64, (checksum + Run(data.subarray(0, (0 + length)), ((rep & 31) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
