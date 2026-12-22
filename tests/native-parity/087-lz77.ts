const InputSize: number = ((1 << 21) | 0);

const Window: number = 32768;

const MinMatch: number = 4;

const MaxMatch: number = 255;

const HashBits: number = 15;

function Generate(buffer: Uint8Array): void {
    let seed: number = 123456789;
    let i: number = 0;
    while ((i < buffer.length)) {
        (seed = (((Math.imul(seed, 1103515245) >>> 0) + 12345) >>> 0));
        let r: number = ((seed >>> 8) >>> 0);
        if (((i > 64) && ((((r & 3) >>> 0)) !== 0))) {
            let distance: number = (Math.min(((1 + (((((((r >>> 2) >>> 0)) % 4000) >>> 0)) | 0)) | 0), i) | 0);
            let length: number = ((3 + (((((((r >>> 14) >>> 0)) % 40) >>> 0)) | 0)) | 0);
            for (let k: number = 0; ((k < length) && (i < buffer.length)); (k = ((k + 1) | 0)), (i = ((i + 1) | 0))) {
                (buffer[i] = buffer[((i - distance) | 0)]);
            }
        }
        else {
            (buffer[(i++)] = ((((97 + (((((r >>> 4) >>> 0)) % 26) >>> 0)) >>> 0)) & 255));
        }
    }
}

function Hash4(data: Uint8Array, pos: number): number {
    let v: number = ((((((data[pos] | (((data[((pos + 1) | 0)] >>> 0) << 8) >>> 0)) >>> 0) | (((data[((pos + 2) | 0)] >>> 0) << 16) >>> 0)) >>> 0) | (((data[((pos + 3) | 0)] >>> 0) << 24) >>> 0)) >>> 0);
    return ((((Math.imul(v, 2654435761) >>> 0)) >>> (((32 - HashBits) | 0))) >>> 0);
}

function Compress(src: Uint8Array, dst: Uint8Array, head: Int32Array, matches: { value: number }): number {
    for (let i: number = 0; (i < head.length); (i = ((i + 1) | 0))) {
        (head[i] = ((-1) | 0));
    }
    let size: number = src.length;
    let output: number = 0;
    let pos: number = 0;
    (matches.value = 0);
    while ((pos < size)) {
        let flagPos: number = (output++);
        let flags: number = 0;
        for (let bit: number = 0; ((bit < 8) && (pos < size)); (bit = ((bit + 1) | 0))) {
            let bestLength: number = 0;
            let bestDistance: number = 0;
            if ((((pos + MinMatch) | 0) <= size)) {
                let h: number = Hash4(src, pos);
                let candidate: number = head[h];
                (head[h] = pos);
                if (((candidate >= 0) && (((pos - candidate) | 0) <= Window))) {
                    let limit: number = (Math.min(((size - pos) | 0), MaxMatch) | 0);
                    let length: number = 0;
                    while (((length < limit) && (src[((candidate + length) | 0)] === src[((pos + length) | 0)]))) {
                        (length = ((length + 1) | 0));
                    }
                    if ((length >= MinMatch)) {
                        (bestLength = length);
                        (bestDistance = ((pos - candidate) | 0));
                    }
                }
            }
            if ((bestLength > 0)) {
                (flags = ((flags | ((((1 << bit) | 0)) & 255)) & 255));
                (dst[(output++)] = ((((bestDistance & 255) | 0)) & 255));
                (dst[(output++)] = ((((bestDistance >> 8) | 0)) & 255));
                (dst[(output++)] = (bestLength & 255));
                (pos = ((pos + bestLength) | 0));
                (matches.value = ((matches.value + 1) | 0));
            }
            else {
                (dst[(output++)] = src[(pos++)]);
            }
        }
        (dst[flagPos] = flags);
    }
    return output;
}

function Decompress(src: Uint8Array, size: number, dst: Uint8Array): number {
    let input: number = 0;
    let output: number = 0;
    while ((input < size)) {
        let flags: number = src[(input++)];
        for (let bit: number = 0; (((bit < 8) && (input < size)) && (output < dst.length)); (bit = ((bit + 1) | 0))) {
            if (((((flags & (((1 << bit) | 0))) | 0)) !== 0)) {
                let distance: number = ((src[input] | ((src[((input + 1) | 0)] << 8) | 0)) | 0);
                let length: number = src[((input + 2) | 0)];
                (input = ((input + 3) | 0));
                for (let k: number = 0; (k < length); (k = ((k + 1) | 0)), (output = ((output + 1) | 0))) {
                    (dst[output] = dst[((output - distance) | 0)]);
                }
            }
            else {
                (dst[(output++)] = src[(input++)]);
            }
        }
    }
    return output;
}

function Same(a: Uint8Array, b: Uint8Array): boolean {
    for (let i: number = 0; (i < a.length); (i = ((i + 1) | 0))) {
        if ((a[i] !== b[i])) {
            return false;
        }
    }
    return true;
}

function main(): void {
    let input: Uint8Array = new Uint8Array(InputSize);
    let compressed: Uint8Array = new Uint8Array(((((InputSize + ((InputSize / 8) | 0)) | 0) + 16) | 0));
    let output: Uint8Array = new Uint8Array(InputSize);
    let head: Int32Array = new Int32Array(((1 << HashBits) | 0));
    Generate(input);
    let totalCompressed: bigint = BigInt(0);
    let matches: number = 0;
    let ok: boolean = true;
    for (let round: number = 0; (round < 4); (round = ((round + 1) | 0))) {
        let compressedSize: number = Compress(input, compressed, head, { get value(): number { return matches; }, set value(_reference1Value: number) { matches = _reference1Value; } });
        let restored: number = Decompress(compressed, compressedSize, output);
        if (((restored !== InputSize) || (!Same(input, output)))) {
            (ok = false);
        }
        (totalCompressed = BigInt.asIntN(64, (totalCompressed + BigInt(compressedSize))));
        (input[(Math.imul(round, 1000) | 0)] = ((input[(Math.imul(round, 1000) | 0)] ^ 1) & 255));
    }
    let checksum: number = 0;
    for (const b of output) {
        (checksum = (((Math.imul(checksum, 31) >>> 0) + b) >>> 0));
    }
    console.log(String(totalCompressed));
    console.log(String(matches));
    console.log((ok ? "True" : "False"));
    console.log(String(checksum));
    return;
}

main();
