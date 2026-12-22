import * as _dotnetCollections from "./support/collections.ts";

function fromCodeUnits(units: Uint16Array, start = 0, count = units.length): string {
    let text = "";
    for (let i = start; i < start + count; i++) text += String.fromCharCode(units[i]);
    return text;
}

function trimNet(text: string): string {
    let start = 0;
    let end = text.length;
    const space = (c: number): boolean =>
        (c >= 9 && c <= 13) || c === 32 || c === 133 || c === 160 || c === 5760 ||
        (c >= 8192 && c <= 8202) || c === 8232 || c === 8233 || c === 8239 ||
        c === 8287 || c === 12288;
    while (start < end && space(text.charCodeAt(start))) start++;
    while (end > start && space(text.charCodeAt(end - 1))) end--;
    return text.slice(start, end);
}

function Run(text: string): number {
    return ((text === null || trimNet(text) === "") ? 1 : 0);
}

function BuildCorpus(): (string | null)[] {
    let fixtures: (string | null)[] = ["", " \t", "ab/", "/ab", "/", "//", "//ab///", " \tAbx /aBab \t", "ab/END/ab", "X9AaZz", "007", "\u002B2147483647", "-2147483648", "2147483648", "-", null, "a", "a "];
    const alphabet: string = "ab/ \tAaBbXzZ09_#eFgp12-\u002B";
    let corpus: (string | null)[] = new Array<string | null>(512).fill("");
    _dotnetCollections.copy(fixtures, 0, corpus, 0, fixtures.length);
    let buffer: Uint16Array = new Uint16Array(128);
    let state: number = 1987;
    for (let i: number = fixtures.length; (i < corpus.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        let length: number = (((((((state >>> 16) >>> 0)) % 128) >>> 0)) | 0);
        for (let j: number = 0; (j < length); (j = ((j + 1) | 0))) {
            (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
            let unit: number = alphabet.charCodeAt((((((((state >>> 16) >>> 0)) % (alphabet.length >>> 0)) >>> 0)) | 0));
            if (((((i & 7) | 0)) === 0)) {
                (unit = (((((j & 1) | 0)) === 0) ? 32 : 9));
            }
            (buffer[j] = unit);
        }
        (corpus[i] = fromCodeUnits(buffer, 0, length));
    }
    return corpus;
}

function main(): void {
    let nullResult: number = Run(null);
    if ((nullResult !== 1)) {
        throw new Error("Main returned " + 1);
    }
    let corpus: (string | null)[] = BuildCorpus();
    let checksum: number = (Math.imul((((2166136261 ^ nullResult) >>> 0)), 16777619) >>> 0);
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
