import * as _dotnetParsing from "./support/parsing.ts";

function Project(input: string): string {
    let pattern: _dotnetParsing.Regex = new _dotnetParsing.Regex("\\A(?:(?\u003Cdecimal\u003E[0-9]\u002B\\.[0-9]\u002B)|(?\u003Cwhole\u003E[0-9]\u002B))(?(decimal)kg|g)\\z");
    let match: _dotnetParsing.Match = pattern.Match(input);
    return (match.Success ? (match.Groups["decimal"].Value + match.Groups["whole"].Value) : "invalid");
}

const Examples: ([string, string])[] = [["0g", "0"], ["12.30kg", "12.30"], ["12kg", "invalid"], ["12.3g", "invalid"], [".4kg", "invalid"], ["6.kg", "invalid"], ["7g!", "invalid"]];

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
