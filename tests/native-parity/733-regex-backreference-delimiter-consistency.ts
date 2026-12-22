import * as _dotnetParsing from "./support/parsing.ts";

const Literal: _dotnetParsing.Regex = new _dotnetParsing.Regex("\\A(?\u003Cquote\u003E[\u0027\u0022])(?\u003Cword\u003E[A-Za-z]*)\\k\u003Cquote\u003E\\z", 8);

function Project(input: string): string {
    let match: _dotnetParsing.Match = Literal.Match(input);
    return (match.Success ? ("word:" + match.Groups["word"].Value) : "invalid");
}

const Examples: ([string, string])[] = [["\u0027red\u0027", "word:red"], ["\u0022blue\u0022", "word:blue"], ["\u0027\u0027", "word:"], ["\u0027bad\u0022", "invalid"], ["\u0022line\u0027", "invalid"], ["\u0027a b\u0027", "invalid"], ["\u0027a\u0027 tail", "invalid"], ["", "invalid"]];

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
