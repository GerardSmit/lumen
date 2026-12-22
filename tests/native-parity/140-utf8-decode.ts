import * as _dotnetCollections from "./support/collections.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function fromCodeUnits(units: Uint16Array, start = 0, count = units.length): string {
    let text = "";
    for (let i = start; i < start + count; i++) text += String.fromCharCode(units[i]);
    return text;
}

function* select<T, R>(source: Iterable<T>, map: (item: T, i: number) => R): Iterable<R> { let i = 0; for (const item of source) yield map(item, i++); }

function Run(bytes: Uint8Array): number {
    return Hash(new TextDecoder("utf-8", { ignoreBOM: true }).decode(bytes));
}

function Hash(value: string): number {
    let hash: number = 2166136261;
    for (const unit of codeUnits(value)) {
        (hash = (Math.imul((((hash ^ unit) >>> 0)), 16777619) >>> 0));
    }
    return hash;
}

function BuildCorpus(): (string)[] {
    let fixtures: (string)[] = ["", "\u00E9", "\u6F22", "A\u00E9\u6F22\u0000", "/ab", "\u0080\u07FF\u0800\uFFFF", "A\uD83D\uDE00\uDBFF\uDFFF\u0000", "\uFFFDX\uFFFD\uFFFD"];
    const alphabet: string = "ab/ Z\u00E9\u6F22\u03A9\u0100\u20AC\u0800\u0000";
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
            (buffer[j] = unit);
        }
        (corpus[i] = fromCodeUnits(buffer, 0, length));
    }
    return corpus;
}

function main(): void {
    let corpus: (Uint8Array)[] = Array.from(select(BuildCorpus(), ((text: string) => new TextEncoder().encode(text))));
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
