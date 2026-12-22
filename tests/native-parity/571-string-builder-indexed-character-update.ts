import * as _dotnetParsing from "./support/parsing.ts";

function Project(input: string): string {
    let sep: number = input.indexOf(String.fromCharCode(124));
    let result: _dotnetParsing.StringBuilder = new _dotnetParsing.StringBuilder(input.slice((((sep + 1) | 0))));
    let index: number = _dotnetParsing.parseInteger(input.slice(0, 0 + sep), true, 32, false);
    if (((index >>> 0) >= (result.Length >>> 0))) {
        return "invalid";
    }
    (result[index] = 35);
    return result.ToString();
}

const Examples: ([string, string])[] = [["0|abc", "#bc"], ["2|aaba", "aa#a"], ["4|abcde", "abcd#"], ["1|x", "invalid"], ["-1|x", "invalid"], ["0|", "invalid"]];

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
