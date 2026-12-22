import * as _dotnetText from "./support/text.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function* select<T, R>(source: Iterable<T>, map: (item: T, i: number) => R): Iterable<R> { let i = 0; for (const item of source) yield map(item, i++); }

function Run(text: string): number {
    let camel: string = Array.from(select(_dotnetText.split(text, 95, 1), (word: string, index: number) => (((index === 0) ? word : (String.fromCharCode(String.fromCharCode(word.charCodeAt(0)).toUpperCase().charCodeAt(0)) + word.slice(1))))), String).join("");
    let hash: number = 0;
    for (const unit of codeUnits(camel)) {
        (hash = (((Math.imul(hash, 31) >>> 0) + unit) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["snake_case", "already", "trailing_", "__reserved_name", "multiple__words", "texture_format_rgb8"];
    let checksum: number = 2166136261;
    for (let rep: number = 0; (rep < 1024); (rep = ((rep + 1) | 0))) {
        for (let i: number = 0; (i < fixtures.length); (i = ((i + 1) | 0))) {
            let input: string = fixtures[(((((i + rep) | 0)) % fixtures.length) | 0)];
            (checksum = (Math.imul((((checksum ^ Run(input)) >>> 0)), 16777619) >>> 0));
        }
    }
    console.log(String(checksum));
    return;
}

main();
