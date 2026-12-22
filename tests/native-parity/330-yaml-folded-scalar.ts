import * as _dotnetText from "./support/text.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let lines: (string)[] = _dotnetText.split(text, 10, 0);
    let result: _dotnetParsing.StringBuilder = new _dotnetParsing.StringBuilder();
    for (let i: number = 0; (i < lines.length); (i = ((i + 1) | 0))) {
        let line: string = ((text: string, c: number) => { let i = 0; while (text.charCodeAt(i) === c) i++; return text.slice(i); })(lines[i], 32);
        if ((((i !== 0) && (line.length !== 0)) && (lines[((i - 1) | 0)].length !== 0))) {
            result.Append(String.fromCharCode(32));
        }
        else {
            if (((i !== 0) && (line.length === 0))) {
                result.Append(String.fromCharCode(10));
            }
        }
        result.Append(line);
    }
    let hash: number = 0;
    for (const unit of codeUnits(result.ToString())) {
        (hash = (((Math.imul(hash, 31) >>> 0) + unit) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["  first\n  second\n\n  third", "  one", "  wrapped\n  phrase\n  line", "  intro\n\n\n  outro", ""];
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
