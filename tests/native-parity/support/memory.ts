import { lines } from "./text.ts";

export class MemoryStream {
    private buffer: Uint8Array;
    private size = 0;
    private position = 0;
    private readonly writable: boolean;
    private readonly expandable: boolean;

    constructor(source: number | Uint8Array = 0, startOrWritable: number | boolean = 0, count?: number, writable = true) {
        this.expandable = typeof source === "number";
        const start = typeof startOrWritable === "number" ? startOrWritable : 0;
        this.writable = typeof startOrWritable === "boolean" ? startOrWritable : writable;
        this.buffer = typeof source === "number" ? new Uint8Array(source) : source.subarray(start, start + (count ?? source.length));
        if (!this.expandable) this.size = this.buffer.length;
    }

    get Length(): bigint { return BigInt(this.size); }
    get Position(): bigint { return BigInt(this.position); }
    set Position(value: bigint) {
        if (value < 0n) throw new RangeError("Negative stream position");
        this.position = Number(value);
    }

    Seek(offset: bigint, origin: number): bigint {
        const base = origin === 0 ? 0 : origin === 1 ? this.position : this.size;
        this.Position = BigInt(base) + offset;
        return this.Position;
    }

    ReadByte(): number { return this.position < this.size ? this.buffer[this.position++] : -1; }

    Read(destination: Uint8Array): number {
        const count = Math.min(destination.length, Math.max(0, this.size - this.position));
        destination.set(this.buffer.subarray(this.position, this.position + count));
        this.position += count;
        return count;
    }

    Write(source: Uint8Array): void {
        const end = this.position + source.length;
        this.ensureCapacity(end);
        if (this.position > this.size) this.buffer.fill(0, this.size, this.position);
        this.buffer.set(source, this.position);
        this.position = end;
        this.size = Math.max(this.size, end);
    }

    WriteByte(value: number): void {
        const end = this.position + 1;
        this.ensureCapacity(end);
        if (this.position > this.size) this.buffer.fill(0, this.size, this.position);
        this.buffer[this.position] = value;
        this.position = end;
        this.size = Math.max(this.size, end);
    }

    SetLength(length: bigint): void {
        if (length < 0n) throw new RangeError("Negative stream length");
        const size = Number(length);
        this.ensureCapacity(size);
        if (size > this.size) this.buffer.fill(0, this.size, size);
        this.size = size;
        this.position = Math.min(this.position, size);
    }

    GetBuffer(): Uint8Array { return this.buffer; }
    ToArray(): Uint8Array { return this.buffer.slice(0, this.size); }

    CopyTo(target: MemoryStream): void {
        if (this.position >= this.size) return;
        target.Write(this.buffer.subarray(this.position, this.size));
        this.position = this.size;
    }

    private ensureCapacity(required: number): void {
        if (!this.writable) throw new Error("Stream is read-only");
        if (required <= this.buffer.length) return;
        if (!this.expandable) throw new Error("Stream cannot grow");
        const next = new Uint8Array(Math.max(256, required, this.buffer.length * 2));
        next.set(this.buffer.subarray(0, this.size));
        this.buffer = next;
    }
}

export class StringReader {
    private readonly lines: IterableIterator<string>;

    constructor(text: string) {
        this.lines = lines(text)[Symbol.iterator]();
    }

    ReadLine(): string | null {
        const line = this.lines.next();
        return line.done ? null : line.value;
    }
}

export class BinaryReader {
    private readonly source: MemoryStream;

    constructor(source: MemoryStream) { this.source = source; }

    ReadByte(): number {
        const value = this.source.ReadByte();
        if (value === -1) throw new RangeError("End of stream");
        return value;
    }

    ReadUInt16(): number { return this.ReadByte() | (this.ReadByte() << 8); }
    ReadInt16(): number { return (this.ReadUInt16() << 16) >> 16; }
    ReadUInt32(): number { return (this.ReadUInt16() | (this.ReadUInt16() << 16)) >>> 0; }
    ReadInt32(): number { return this.ReadUInt32() | 0; }

    Read7BitEncodedInt(): number {
        let value = 0;
        for (let shift = 0; shift <= 28; shift += 7) {
            const byte = this.ReadByte();
            if (shift === 28 && byte > 15) throw new RangeError("Invalid 7-bit integer");
            value |= (byte & 127) << shift;
            if (byte < 128) return value;
        }
        throw new RangeError("Invalid 7-bit integer");
    }
}

export class BinaryWriter {
    private readonly output: MemoryStream;
    private readonly bytes = new Uint8Array(4);
    private readonly view = new DataView(this.bytes.buffer);

    constructor(output: MemoryStream) { this.output = output; }

    WriteByte(value: number): void { this.output.WriteByte(value); }
    WriteUInt16(value: number): void {
        this.view.setUint16(0, value, true);
        this.output.Write(this.bytes.subarray(0, 2));
    }
    WriteUInt32(value: number): void {
        this.view.setUint32(0, value, true);
        this.output.Write(this.bytes);
    }
    WriteBytes(bytes: Uint8Array): void { this.output.Write(bytes); }
    Flush(): void {}
}

export class ByteWriter {
    private data = new Uint8Array(0);
    private written = 0;

    get WrittenSpan(): Uint8Array { return this.data.subarray(0, this.written); }
    get WrittenCount(): number { return this.written; }

    GetSpan(sizeHint = 0): Uint8Array {
        const required = this.written + Math.max(1, sizeHint);
        if (required > this.data.length) {
            const next = new Uint8Array(Math.max(256, required, this.data.length * 2));
            next.set(this.data.subarray(0, this.written));
            this.data = next;
        }
        return this.data.subarray(this.written);
    }

    Advance(count: number): void {
        if (count < 0 || count > this.data.length - this.written) throw new RangeError("Invalid byte advance");
        this.written += count;
    }

    Write(source: Uint8Array): void {
        this.GetSpan(source.length).set(source);
        this.Advance(source.length);
    }
}
