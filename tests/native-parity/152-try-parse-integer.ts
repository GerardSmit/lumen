import * as _dotnetCollections from "./support/collections.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function fromCodeUnits(units: Uint16Array, start = 0, count = units.length): string {
    let text = "";
    for (let i = start; i < start + count; i++) text += String.fromCharCode(units[i]);
    return text;
}

function Run(text: string): number {
    let value: number = 0;
    return (_dotnetParsing.tryParseInt(text, { get value(): number { return value; }, set value(_reference1Value: number) { value = _reference1Value; } }, true, false) ? (value >>> 0) : 2147483649);
}

function BuildCorpus(): (string)[] {
    let fixtures: (string)[] = ["", "0", "000001", "7", "\u002B2147483647", "-2147483648", "2147483648", "-2147483649", "\u002B", "-", "012a", "000000000000001", "11111111111", "-0", " 1", "1 "];
    const alphabet: string = "0123456789";
    let corpus: (string)[] = new Array<string>(512).fill("");
    _dotnetCollections.copy(fixtures, 0, corpus, 0, fixtures.length);
    let buffer: Uint16Array = new Uint16Array(128);
    let state: number = 1987;
    for (let i: number = fixtures.length; (i < corpus.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        let length: number = (((((((state >>> 16) >>> 0)) % 14) >>> 0)) | 0);
        for (let j: number = 0; (j < length); (j = ((j + 1) | 0))) {
            (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
            let unit: number = alphabet.charCodeAt((((((((state >>> 16) >>> 0)) % (alphabet.length >>> 0)) >>> 0)) | 0));
            if (((j === 0) && ((((i & 3) | 0)) === 0))) {
                (unit = 45);
            }
            (buffer[j] = unit);
        }
        (corpus[i] = fromCodeUnits(buffer, 0, length));
    }
    return corpus;
}

function main(): void {
    let corpus: (string)[] = BuildCorpus();
    let checksum: number = 2166136261;
    for (let rep: number = 0; (rep < 64); (rep = ((rep + 1) | 0))) {
        for (let i: number = 0; (i < corpus.length); (i = ((i + 1) | 0))) {
            let index: number = (((((i + rep) | 0)) & 511) | 0);
            let value: number = Run(corpus[index]);
            (checksum = (Math.imul((((checksum ^ value) >>> 0)), 16777619) >>> 0));
        }
    }
    console.log(String(checksum));
    return;
}

main();
