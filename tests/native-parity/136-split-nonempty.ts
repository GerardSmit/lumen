import * as _dotnetText from "./support/text.ts";

import * as _dotnetCollections from "./support/collections.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function fromCodeUnits(units: Uint16Array, start = 0, count = units.length): string {
    let text = "";
    for (let i = start; i < start + count; i++) text += String.fromCharCode(units[i]);
    return text;
}

const Separators: Uint16Array = new Uint16Array([47, 59]);

function Run(text: string): number {
    let digest: number = 2166136261;
    let fields: (string)[] = _dotnetText.split(text, Separators, 1);
    for (const field of fields) {
        for (const unit of codeUnits(field)) {
            (digest = (Math.imul((((digest ^ unit) >>> 0)), 16777619) >>> 0));
        }
        (digest = (Math.imul((((digest ^ (field.length >>> 0)) >>> 0)), 16777619) >>> 0));
    }
    return (Math.imul((((digest ^ (fields.length >>> 0)) >>> 0)), 16777619) >>> 0);
}

function BuildCorpus(): (string)[] {
    let fixtures: (string)[] = ["", " \t", "ab/", "/ab", "/", ";", "/;;/", "/;ab//middle;;z/;", "left;right/", "right/left;", " /;  ;\t/", "ab/END/ab", "X9AaZz", "007", "\u002B2147483647", "-2147483648", "2147483648", "-", "a", "a "];
    const alphabet: string = "ab/; \tAaBbXzZ09_#eFgp12-\u002B";
    let corpus: (string)[] = new Array<string>(512).fill("");
    _dotnetCollections.copy(fixtures, 0, corpus, 0, fixtures.length);
    let buffer: Uint16Array = new Uint16Array(128);
    let state: number = 1987;
    for (let i: number = fixtures.length; (i < corpus.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        let length: number = (((((((state >>> 16) >>> 0)) % 128) >>> 0)) | 0);
        for (let j: number = 0; (j < length); (j = ((j + 1) | 0))) {
            (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
            let unit: number = alphabet.charCodeAt((((((((state >>> 16) >>> 0)) % (alphabet.length >>> 0)) >>> 0)) | 0));
            if (((length >= 6) && ((((i & 7) | 0)) === 0))) {
                if ((j < 3)) {
                    (unit = "ab/".charCodeAt(j));
                }
                else {
                    if ((j >= ((length - 3) | 0))) {
                        (unit = "/ab".charCodeAt(((j - (((length - 3) | 0))) | 0)));
                    }
                }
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
