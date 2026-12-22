import * as _dotnetParsing from "./support/parsing.ts";

function Run(text: string): number {
    let hash: number = 0;
    for (const match of Links.Matches(text)) {
        (hash = (((Math.imul(hash, 37) >>> 0) + (match.Groups[1].Length >>> 0)) >>> 0));
    }
    return hash;
}

const Links: _dotnetParsing.Regex = new _dotnetParsing.Regex("\\[[^\\]\\n]*\\]\\(([^)\\n]*)\\)", 1024);

function main(): void {
    let fixtures: (string)[] = ["[link](readme.md) and [docs](docs/main.md)", "image ![alt](picture.png)", "ab](url) [incomplete](", "[e]() and [a](x)", ""];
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
