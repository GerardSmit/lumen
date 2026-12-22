import * as _dotnetText from "./support/text.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function Run(text: string): number {
    let tokens: (string)[] = _dotnetText.split(text, 32, 1);
    let x: number = 0;
    let y: number = 0;
    for (let i: number = 0; (i < tokens.length); ) {
        let command: number = tokens[(i++)].charCodeAt(0);
        let value: number = _dotnetParsing.parseInt32(tokens[(i++)], true);
        switch (command) {
            case 77:
            case 76:
            {
                (x = value);
                (y = _dotnetParsing.parseInt32(tokens[(i++)], true));
                break;
            }
            case 108:
            {
                (x = ((x + value) | 0));
                (y = ((y + _dotnetParsing.parseInt32(tokens[(i++)], true)) | 0));
                break;
            }
            case 104:
            {
                (x = ((x + value) | 0));
                break;
            }
            case 118:
            {
                (y = ((y + value) | 0));
                break;
            }
            case 72:
            {
                (x = value);
                break;
            }
            case 86:
            {
                (y = value);
                break;
            }
        }
    }
    return (((((Math.imul(x, 127) | 0) + y) | 0)) >>> 0);
}

function main(): void {
    let fixtures: (string)[] = ["M 2 3 l 4 5 h 2 v -3", "M -2 -1 h -4 l 12 3", "M 0 0 L 10 5 l -4 6", "M 7 9 v 1 H 2 V 8"];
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
