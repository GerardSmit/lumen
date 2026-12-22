import * as _dotnetText from "./support/text.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let hash: number = 0;
    for (const pair of _dotnetText.split(text, 38, 0)) {
        let separator: number = pair.indexOf(String.fromCharCode(61));
        if ((separator < 0)) {
            continue;
        }
        let value: string = decodeURIComponent(pair.slice((((separator + 1) | 0))));
        (hash = (((Math.imul(hash, 31) >>> 0) + (separator >>> 0)) >>> 0));
        for (const character of codeUnits(value)) {
            (hash = (((Math.imul(hash, 31) >>> 0) + character) >>> 0));
        }
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["q=hello%20world\u0026page=01", "name=x%2By\u0026empty=", "a=%21%26%3D\u0026z=2", "alone", "c=%41%42", ""];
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
