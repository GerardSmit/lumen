import * as _dotnetText from "./support/text.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function Project(input: string): string {
    let fields: (string)[] = _dotnetText.split(input, 124, 0);
    let source: string = fields[0];
    let size: number = source.length;
    let step: number = _dotnetParsing.parseInteger(fields[3], true, 32, false);
    if ((step === 0)) {
        return "invalid";
    }
    function Bound(part: string, first: boolean): number {
        if ((part.length === 0)) {
            return ((step > 0) ? ((first ? 0 : size)) : ((first ? ((size - 1) | 0) : ((-1) | 0))));
        }
        let i: number = _dotnetParsing.parseInteger(part, true, 32, false);
        if ((i < 0)) {
            (i = ((i + size) | 0));
        }
        return ((step > 0) ? Math.min(Math.max(i, 0), size) : Math.min(Math.max(i, ((-1) | 0)), ((size - 1) | 0)));
    }
    let start: number = Bound(fields[1], true);
    let stop: number = Bound(fields[2], false);
    let result: _dotnetParsing.StringBuilder = new _dotnetParsing.StringBuilder();
    for (let i: number = start; ((step > 0) ? (i < stop) : (i > stop)); (i = ((i + step) | 0))) {
        result.Append(String.fromCharCode(source.charCodeAt(i)));
    }
    return result.ToString();
}

const Examples: ([string, string])[] = [["abcdef|||-1", "fedcba"], ["abcdef||-1|-1", ""], ["abcdef|1|5|2", "bd"], ["abcdef|8|-8|-2", "fdb"], ["abcdef|-3||1", "def"], ["abc|||0", "invalid"], ["|||-1", ""]];

function Run(): number {
    let hash: number = 2166136261;
    for (const [input, expected] of Examples) {
        let result: string = Project(input);
        if ((!(result === expected))) {
            throw new Error(("" + "For \u0027" + input + "\u0027 got \u0027" + result + "\u0027, expected \u0027" + expected + "\u0027."));
        }
        for (const value of new TextEncoder().encode(result)) {
            (hash = (Math.imul((((hash ^ value) >>> 0)), 16777619) >>> 0));
        }
        (hash = (Math.imul((((hash ^ 255) >>> 0)), 16777619) >>> 0));
    }
    return hash;
}

function main(): void {
    let checksum: bigint = BigInt(0);
    for (let repeat: number = 0; (repeat < 256); (repeat = ((repeat + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + BigInt(Run()))));
    }
    console.log(String(checksum));
    return;
}

main();
