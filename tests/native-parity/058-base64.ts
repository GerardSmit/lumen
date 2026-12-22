const size = 6 * 1024 * 1024 + 2;
const padding = 61;

function buildAlphabet(): Uint8Array {
    const alphabet = new Uint8Array(64);
    for (let i = 0; i < 26; i++) {
        alphabet[i] = 65 + i;
        alphabet[26 + i] = 97 + i;
    }
    for (let i = 0; i < 10; i++) alphabet[52 + i] = 48 + i;
    alphabet[62] = 43;
    alphabet[63] = 47;
    return alphabet;
}

function encode(input: Uint8Array, alphabet: Uint8Array, output: Uint8Array): number {
    let written = 0;
    let i = 0;
    for (; i + 2 < input.length; i += 3) {
        const triple = (input[i] << 16) | (input[i + 1] << 8) | input[i + 2];
        output[written++] = alphabet[(triple >>> 18) & 63];
        output[written++] = alphabet[(triple >>> 12) & 63];
        output[written++] = alphabet[(triple >>> 6) & 63];
        output[written++] = alphabet[triple & 63];
    }
    if (i < input.length) {
        let triple = input[i] << 16;
        if (i + 1 < input.length) triple |= input[i + 1] << 8;
        output[written++] = alphabet[(triple >>> 18) & 63];
        output[written++] = alphabet[(triple >>> 12) & 63];
        output[written++] = i + 1 < input.length ? alphabet[(triple >>> 6) & 63] : padding;
        output[written++] = padding;
    }
    return written;
}

function decode(input: Uint8Array, length: number, reverse: Int8Array, output: Uint8Array): number {
    let written = 0;
    for (let i = 0; i < length; i += 4) {
        let triple = (reverse[input[i]] << 18) | (reverse[input[i + 1]] << 12);
        output[written++] = triple >>> 16;
        if (input[i + 2] === padding) break;
        triple |= reverse[input[i + 2]] << 6;
        output[written++] = triple >>> 8;
        if (input[i + 3] === padding) break;
        triple |= reverse[input[i + 3]];
        output[written++] = triple;
    }
    return written;
}

function main(): void {
    const data = new Uint8Array(size);
    const encoded = new Uint8Array(Math.trunc((size + 2) / 3) * 4);
    const decoded = new Uint8Array(size);
    const reverse = new Int8Array(256);
    for (let i = 0; i < reverse.length; i++) reverse[i] = -1;
    const alphabet = buildAlphabet();
    for (let i = 0; i < alphabet.length; i++) reverse[alphabet[i]] = i;
    let seed = 123456789;
    for (let i = 0; i < data.length; i++) {
        seed ^= seed << 13;
        seed ^= seed >>> 17;
        seed ^= seed << 5;
        data[i] = seed >>> 11;
    }
    const encodedLength = encode(data, alphabet, encoded);
    const decodedLength = decode(encoded, encodedLength, reverse, decoded);
    let hash = 2166136261;
    for (let i = 0; i < encodedLength; i++) hash = Math.imul(hash ^ encoded[i], 16777619);
    let same = decodedLength === data.length;
    for (let i = 0; same && i < data.length; i++) same = data[i] === decoded[i];
    console.log(encodedLength);
    console.log(hash >>> 0);
    console.log(encoded[encodedLength - 1] === padding ? 1 : 0);
    console.log(decodedLength);
    console.log(same ? "True" : "False");
}

main();
