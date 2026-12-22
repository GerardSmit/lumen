import * as _dotnetParsing from "./support/parsing.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let visible: string = Csi.Replace(text, "");
    let checksum: number = 0;
    for (const character of codeUnits(visible)) {
        (checksum = (((Math.imul(checksum, 31) >>> 0) + character) >>> 0));
    }
    return checksum;
}

const Csi: _dotnetParsing.Regex = new _dotnetParsing.Regex("\\x1b\\[[0-9;]*[@-~]", 1024);

function main(): void {
    let fixtures: (string)[] = ["plain text", "red\u001B[31m and \u001B[0m", "line\u001B[2J\u001B[1;10Hnext", "\u001B[7m", "text ] alternative", ""];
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
