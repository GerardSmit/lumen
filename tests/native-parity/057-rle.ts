const size = 8 * 1024 * 1024;

function encode(input: Uint8Array, output: Uint8Array): number {
    let written = 0;
    for (let i = 0; i < input.length;) {
        const value = input[i];
        let run = 1;
        while (i + run < input.length && run < 255 && input[i + run] === value) run++;
        output[written++] = run;
        output[written++] = value;
        i += run;
    }
    return written;
}

function decode(input: Uint8Array, length: number, output: Uint8Array): number {
    let written = 0;
    for (let i = 0; i < length; i += 2) {
        const run = input[i];
        const value = input[i + 1];
        for (let j = 0; j < run; j++) output[written++] = value;
    }
    return written;
}

function sameBytes(a: Uint8Array, b: Uint8Array): boolean {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
        if (a[i] !== b[i]) return false;
    }
    return true;
}

function main(): void {
    const data = new Uint8Array(size);
    const encoded = new Uint8Array(2 * size);
    const decoded = new Uint8Array(size);
    let seed = 5381;
    let pos = 0;
    while (pos < size) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        const value = (seed >>> 24) & 7;
        const run = (seed >>> 8) % 64 === 0 ? 200 + (seed >>> 14) % 400 : 1 + (seed >>> 16) % 6;
        for (let j = 0; j < run && pos < size; j++) data[pos++] = value;
    }
    const encodedLength = encode(data, encoded);
    const decodedLength = decode(encoded, encodedLength, decoded);
    let hash = 2166136261;
    for (let i = 0; i < encodedLength; i++) hash = Math.imul(hash ^ encoded[i], 16777619);
    console.log(encodedLength);
    console.log(decodedLength);
    console.log(hash >>> 0);
    console.log(decodedLength === size && sameBytes(data, decoded) ? "True" : "False");
}

main();
