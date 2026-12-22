import * as calendar from "./support/calendar.ts";

import * as _dotnetText from "./support/text.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let fields: (string)[] = _dotnetText.split(text, 124, 0);
    let date: bigint = calendar.date(_dotnetParsing.parseInt32(fields[0], true), _dotnetParsing.parseInt32(fields[1], true), _dotnetParsing.parseInt32(fields[2], true));
    let formatted: string = calendar.formatDate(date);
    let hash: number = 0;
    for (const character of codeUnits(formatted)) {
        (hash = (((Math.imul(hash, 31) >>> 0) + character) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["2026|12|19", "2040|2|29", "2000|1|1", "1999|3|9", "2042|6|11"];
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
