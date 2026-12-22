import * as _dotnetMemory from "./support/memory.ts";

const Riff: number = 1179011410;

const Wave: number = 1163280727;

const Junk: number = 1263424842;

const Format: number = 544501094;

const Data: number = 1635017060;

const Frames: number = 511;

function BuildWave(): Uint8Array {
    let buffer: _dotnetMemory.MemoryStream = new _dotnetMemory.MemoryStream();
    let writer: _dotnetMemory.BinaryWriter = new _dotnetMemory.BinaryWriter(buffer);
    writer.WriteUInt32(Riff);
    writer.WriteUInt32(((48 + (Math.imul(Frames, 4) | 0)) | 0));
    writer.WriteUInt32(Wave);
    writer.WriteUInt32(Junk);
    writer.WriteUInt32(3);
    writer.WriteUInt32(197121);
    writer.WriteUInt32(Format);
    writer.WriteUInt32(16);
    writer.WriteUInt16((1 & 65535));
    writer.WriteUInt16((2 & 65535));
    writer.WriteUInt32(48000);
    writer.WriteUInt32(192000);
    writer.WriteUInt16((4 & 65535));
    writer.WriteUInt16((16 & 65535));
    writer.WriteUInt32(Data);
    writer.WriteUInt32((Math.imul(Frames, 4) | 0));
    for (let i: number = 0; (i < Frames); (i = ((i + 1) | 0))) {
        writer.WriteUInt16(((((((Math.imul(i, 331) | 0) - 500) | 0)) << 16) >> 16));
        writer.WriteUInt16(((((((Math.imul(i, 257) | 0) + 300) | 0)) << 16) >> 16));
    }
    writer.Flush();
    return buffer.ToArray();
}

function ReadPcm(wave: Uint8Array, checksum: number): number {
    let stream: _dotnetMemory.MemoryStream = new _dotnetMemory.MemoryStream(wave, false);
    let reader: _dotnetMemory.BinaryReader = new _dotnetMemory.BinaryReader(stream);
    if ((((reader.ReadUInt32() !== Riff) || (BigInt(reader.ReadUInt32()) !== BigInt(((wave.length - 8) | 0)))) || (reader.ReadUInt32() !== Wave))) {
        throw new Error();
    }
    let stereoPcm: boolean = false;
    while ((stream.Position < stream.Length)) {
        let chunk: number = reader.ReadUInt32();
        let size: number = reader.ReadUInt32();
        let end: bigint = BigInt.asIntN(64, (BigInt.asIntN(64, (stream.Position + BigInt(size))) + BigInt((BigInt(((size & 1) >>> 0))))));
        if ((end > stream.Length)) {
            throw new Error();
        }
        if (((chunk === Format) && (size >= 16))) {
            let codec: number = reader.ReadUInt16();
            let channels: number = reader.ReadUInt16();
            (stream.Position = BigInt.asIntN(64, (stream.Position + BigInt(10))));
            (stereoPcm = (((codec === 1) && (channels === 2)) && (reader.ReadUInt16() === 16)));
        }
        else {
            if ((((chunk === Data) && stereoPcm) && (((size % 4) >>> 0) === 0))) {
                for (let frame: number = 0; (frame < ((size / 4) >>> 0)); (frame = ((frame + 1) >>> 0))) {
                    let left: number = reader.ReadInt16();
                    let right: number = reader.ReadInt16();
                    (checksum = (Math.imul((((checksum ^ (left >>> 0)) >>> 0)), 16777619) >>> 0));
                    (checksum = (Math.imul((((checksum ^ (right >>> 0)) >>> 0)), 16777619) >>> 0));
                    (checksum = (Math.imul((((checksum ^ (((((((left + right) | 0)) / 2) | 0)) >>> 0)) >>> 0)), 16777619) >>> 0));
                }
                return checksum;
            }
        }
        (stream.Position = end);
    }
    throw new Error();
}

function main(): void {
    let wave: Uint8Array = BuildWave();
    let checksum: number = 2166136261;
    for (let i: number = 0; (i < 2048); (i = ((i + 1) | 0))) {
        (checksum = ReadPcm(wave, checksum));
    }
    console.log(String(checksum));
    return;
}

main();
