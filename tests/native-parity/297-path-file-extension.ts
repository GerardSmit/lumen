import * as _dotnetText from "./support/text.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let suffix: string = _dotnetText.extension(text);
    let hash: number = 0;
    for (const character of codeUnits(suffix)) {
        (hash = (((Math.imul(hash, 31) >>> 0) + character) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["dir/file.json", "a.b/file", "a/.dotfile", "C:/dir/version.02.zip", "trailing.", "bare", "", "x/a.v3"];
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
