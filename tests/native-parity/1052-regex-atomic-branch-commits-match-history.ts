import * as _dotnetParsing from "./support/parsing.ts";

const Choice: _dotnetParsing.Regex = new _dotnetParsing.Regex("\\A(?\u003Eab|a)(?\u003Ctail\u003E[bc])\\z");

function Project(input: string): string {
    let match: _dotnetParsing.Match = Choice.Match(input);
    return (match.Success ? match.Groups["tail"].Value : "invalid");
}

const Examples: ([string, string])[] = [["ab", "invalid"], ["abb", "b"], ["abc", "c"], ["ac", "c"], ["abbb", "invalid"], ["a", "invalid"], ["bac", "invalid"], ["", "invalid"]];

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
