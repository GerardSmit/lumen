import * as _dotnetMemory from "./support/memory.ts";

const Width: number = 64;

const Height: number = 48;

function BuildImage(): Uint8Array {
    let stream: _dotnetMemory.MemoryStream = new _dotnetMemory.MemoryStream();
    let writer: _dotnetMemory.BinaryWriter = new _dotnetMemory.BinaryWriter(stream);
    writer.WriteBytes(new Uint8Array([0, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    writer.WriteUInt16((Width & 65535));
    writer.WriteUInt16((Height & 65535));
    writer.WriteByte((24 & 255));
    writer.WriteByte((32 & 255));
    for (let pixel: number = 0, packet: number = 0; (pixel < (Math.imul(Width, Height) | 0)); (packet = ((packet + 1) | 0))) {
        let repeat: boolean = ((((packet & 1) | 0)) === 0);
        let length: number = (Math.min(((1 + (((Math.imul(packet, 13) | 0) % 97) | 0)) | 0), ((Width - ((pixel % Width) | 0)) | 0)) | 0);
        writer.WriteByte((((((((length - 1) | 0)) | ((repeat ? 128 : 0))) | 0)) & 255));
        let colors: number = (repeat ? 1 : length);
        for (let i: number = 0; (i < colors); (i = ((i + 1) | 0))) {
            writer.WriteByte((((Math.imul((((pixel + i) | 0)), 11) | 0)) & 255));
            writer.WriteByte((((((Math.imul((((pixel + i) | 0)), 17) | 0) + 3) | 0)) & 255));
            writer.WriteByte((((((Math.imul((((pixel + i) | 0)), 23) | 0) + 5) | 0)) & 255));
        }
        (pixel = ((pixel + length) | 0));
    }
    writer.Flush();
    return stream.ToArray();
}

function ReadColor(reader: _dotnetMemory.BinaryReader): number {
    let blue: number = reader.ReadByte();
    let green: number = reader.ReadByte();
    let red: number = reader.ReadByte();
    return ((((blue | (((green << 8) >>> 0))) >>> 0) | (((red << 16) >>> 0))) >>> 0);
}

function DecodeImage(encoded: Uint8Array, checksum: number): number {
    let stream: _dotnetMemory.MemoryStream = new _dotnetMemory.MemoryStream(encoded, false);
    let reader: _dotnetMemory.BinaryReader = new _dotnetMemory.BinaryReader(stream);
    let idLength: number = reader.ReadByte();
    if (((reader.ReadByte() !== 0) || (reader.ReadByte() !== 10))) {
        throw new Error();
    }
    (stream.Position = BigInt(12));
    let width: number = reader.ReadUInt16();
    let height: number = reader.ReadUInt16();
    if (((((reader.ReadByte() !== 24) || (reader.ReadByte() !== 32)) || (width !== Width)) || (height !== Height))) {
        throw new Error();
    }
    (stream.Position = BigInt.asIntN(64, (stream.Position + BigInt(idLength))));
    let pixels: Uint32Array = new Uint32Array((Math.imul(width, height) | 0));
    for (let pixel: number = 0; (pixel < pixels.length); ) {
        let header: number = reader.ReadByte();
        let length: number = (((((header & 127) | 0)) + 1) | 0);
        if ((length > ((pixels.length - pixel) | 0))) {
            throw new Error();
        }
        if (((((header & 128) | 0)) !== 0)) {
            pixels.fill(ReadColor(reader), pixel, pixel + length);
        }
        else {
            for (let i: number = 0; (i < length); (i = ((i + 1) | 0))) {
                (pixels[((pixel + i) | 0)] = ReadColor(reader));
            }
        }
        (pixel = ((pixel + length) | 0));
    }
    for (const pixel of pixels) {
        (checksum = (Math.imul((((checksum ^ pixel) >>> 0)), 16777619) >>> 0));
    }
    return checksum;
}

function main(): void {
    let image: Uint8Array = BuildImage();
    let checksum: number = 2166136261;
    for (let i: number = 0; (i < 512); (i = ((i + 1) | 0))) {
        (checksum = DecodeImage(image, checksum));
    }
    console.log(String(checksum));
    return;
}

main();
