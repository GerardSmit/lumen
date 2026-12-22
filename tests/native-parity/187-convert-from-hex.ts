import * as binary from "./support/binary.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function fromCodeUnits(units: Uint16Array, start = 0, count = units.length): string {
    let text = "";
    for (let i = start; i < start + count; i++) text += String.fromCharCode(units[i]);
    return text;
}

const DataLength: number = 4127;

const Repetitions: number = 96;

function Run(encoded: string, start: number): bigint {
    let result: number = 2166136261;
    let decoded: Uint8Array = new Uint8Array(((((encoded.length / 2) | 0) - start) | 0));
    let written: number = 0;
    let status: number = binary.fromHex(encoded.slice((Math.imul(start, 2) | 0)), decoded, { get value(): number { return _; }, set value(_reference1Value: number) { _ = _reference1Value; } }, { get value(): number { return written; }, set value(_reference2Value: number) { written = _reference2Value; } });
    if (((status !== 0) || (written !== decoded.length))) {
        throw new Error();
    }
    for (const value of decoded) {
        (result = (Math.imul((((result ^ value) >>> 0)), 16777619) >>> 0));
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
    let mixed: Uint16Array = Uint16Array.from(codeUnits(binary.toHex(data)));
    for (let i: number = 0; (i < mixed.length); (i = ((i + 1) | 0))) {
        if (((((i & 2) | 0)) !== 0)) {
            (mixed[i] = String.fromCharCode(mixed[i]).toLowerCase().charCodeAt(0));
        }
    }
    let encoded: string = fromCodeUnits(mixed);
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + Run(encoded, ((rep & 31) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
