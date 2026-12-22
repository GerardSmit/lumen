export function view(bytes: Uint8Array): DataView {
    return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
}

export function toHex(bytes: Uint8Array): string {
    const digits = "0123456789ABCDEF";
    let text = "";
    for (const byte of bytes) text += digits[byte >>> 4] + digits[byte & 15];
    return text;
}

export function hexBytes(text: string): Uint8Array {
    if (text.length % 2 !== 0) throw new RangeError("A hex byte needs two digits");
    const result = new Uint8Array(text.length / 2);
    const consumed = { value: 0 };
    const written = { value: 0 };
    if (fromHex(text, result, consumed, written) !== 0) throw new RangeError("Invalid hexadecimal data");
    return result;
}

export function fromHex(text: string, destination: Uint8Array,
                        consumed: { value: number }, written: { value: number }): number {
    consumed.value = written.value = 0;
    for (let offset = 0; offset < text.length; offset += 2) {
        if (written.value === destination.length) return 1;
        if (offset + 1 === text.length) return 2;
        const pair = text.slice(offset, offset + 2);
        if (!/^[0-9a-f]{2}$/i.test(pair)) return 3;
        destination[written.value++] = Number.parseInt(pair, 16);
        consumed.value += 2;
    }
    return 0;
}

function convertGuidEndian(bytes: Uint8Array): Uint8Array {
    const result = bytes.slice();
    result.subarray(0, 4).reverse();
    result.subarray(4, 6).reverse();
    result.subarray(6, 8).reverse();
    return result;
}

export class Guid {
    private readonly bytes: Uint8Array;

    constructor(bytes: Uint8Array, bigEndian = false) {
        if (bytes.length !== 16) throw new RangeError("A GUID has 16 bytes");
        this.bytes = bigEndian ? convertGuidEndian(bytes) : bytes.slice();
    }

    TryWriteBytes(destination: Uint8Array): boolean {
        if (destination.length < 16) return false;
        destination.set(this.bytes);
        return true;
    }
}

export class BitArray {
    private readonly bytes: Uint8Array;

    constructor(bytes: Uint8Array) { this.bytes = bytes.slice(); }
    get Length(): number { return this.bytes.length * 8; }
    get(index: number): boolean { return (this.bytes[index >>> 3] & (1 << (index & 7))) !== 0; }

    And(other: BitArray): this {
        if (other.bytes.length !== this.bytes.length) throw new RangeError("Bit-array sizes differ");
        for (let i = 0; i < this.bytes.length; i++) this.bytes[i] &= other.bytes[i];
        return this;
    }
}

export function arrayEqual<T>(a: ArrayLike<T>, b: ArrayLike<T>): boolean {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
    return true;
}

export function reverse32(x: number): number {
    return ((x >>> 24) | ((x >>> 8) & 0xFF00) | ((x << 8) & 0xFF0000) | (x << 24)) >>> 0;
}

export function reverseWords(source: Uint32Array, target: Uint32Array): void {
    for (let i = 0; i < source.length; i++) target[i] = reverse32(source[i]);
}

export function halfToNumber(bits: number): number {
    const negative = (bits & 0x8000) !== 0;
    const exponent = (bits >>> 10) & 31;
    const fraction = bits & 1023;
    const value = exponent === 31 ? (fraction === 0 ? Infinity : NaN) :
        exponent === 0 ? fraction * 2 ** -24 : (1024 + fraction) * 2 ** (exponent - 25);
    return negative ? -value : value;
}

const scratch = new DataView(new ArrayBuffer(8));

export function bitsToDouble(bits: bigint): number {
    scratch.setBigUint64(0, bits, true);
    return scratch.getFloat64(0, true);
}

export function doubleToBits(value: number): bigint {
    scratch.setFloat64(0, value, true);
    return scratch.getBigUint64(0, true);
}

export function floatToBits(value: number): number {
    scratch.setFloat32(0, value, true);
    return scratch.getUint32(0, true);
}

export function ilogb(value: number): number {
    if (value === 0) return -2147483648;
    if (!Number.isFinite(value)) return 2147483647;
    const bits = doubleToBits(Math.abs(value));
    const exponent = Number(bits >> 52n);
    if (exponent !== 0) return exponent - 1023;
    return bits.toString(2).length - 1 - 1074;
}

export function blockCopy(source: ArrayBufferView, start: number, target: ArrayBufferView,
                          offset: number, length: number): void {
    const from = new Uint8Array(source.buffer, source.byteOffset + start, length);
    const to = new Uint8Array(target.buffer, target.byteOffset, target.byteLength);
    to.set(from, offset);
}

export function nextUp(value: number): number {
    if (Number.isNaN(value) || value === Infinity) return value;
    if (value === 0) return Number.MIN_VALUE;
    return bitsToDouble(doubleToBits(value) + (value < 0 ? -1n : 1n));
}

export function scaleByPowerOfTwo(value: number, exponent: number): number {
    if (numberIsSpecial(value)) return value;
    while (exponent > 1023) {
        value *= 2 ** 1023;
        if (!Number.isFinite(value)) return value;
        exponent -= 1023;
    }
    while (exponent < -1022) {
        value *= 2 ** -969;
        if (value === 0) return value;
        exponent += 969;
    }
    return value * 2 ** exponent;
}

function numberIsSpecial(value: number): boolean {
    return value === 0 || !Number.isFinite(value);
}

export function ieeeRemainder(value: number, divisor: number): number {
    const r = value % divisor;
    if (r === 0 || !Number.isFinite(r)) return r;
    const magnitude = Math.abs(divisor);
    const twiceR = Math.abs(r) * 2;
    if (twiceR < magnitude) return r;
    if (twiceR === magnitude && Math.trunc(value / divisor) % 2 === 0) return r;
    return r - Math.sign(r) * magnitude;
}

export function castSpan<T extends ArrayBufferView>(
    source: ArrayBufferView,
    destination: { new(buffer: ArrayBufferLike, offset: number, length: number): T; BYTES_PER_ELEMENT: number },
): T {
    const size = destination.BYTES_PER_ELEMENT;
    const length = Math.floor(source.byteLength / size);
    if (source.byteOffset % size === 0) return new destination(source.buffer, source.byteOffset, length);
    const aligned = new Uint8Array(source.buffer, source.byteOffset, length * size).slice();
    return new destination(aligned.buffer, 0, length);
}
