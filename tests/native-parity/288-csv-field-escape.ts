import * as _dotnetText from "./support/text.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let encoded: string = ((_dotnetText.indexOfAny(text, new Uint16Array([44, 34, 13, 10])) >= 0) ? (("\u0022" + text.replaceAll("\u0022", () => "\u0022\u0022")) + "\u0022") : text);
    let hash: number = 2166136261;
    for (const character of codeUnits(encoded)) {
        (hash = (Math.imul((((hash ^ character) >>> 0)), 16777619) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["name", "He said \u0022yes\u0022", "a,b", "", "line\r\nnext", "\u0022"];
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
