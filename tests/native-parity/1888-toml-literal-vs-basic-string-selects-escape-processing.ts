import * as _dotnetParsing from "./support/parsing.ts";

function Project(input: string): string {
    if ((((input.length < 2) || ((value1: number) => !(((value1 === 39) || (value1 === 34))))(input.charCodeAt(0))) || (input.charCodeAt(0) !== input[input.length - 1]))) {
        return "invalid";
    }
    let result: _dotnetParsing.StringBuilder = new _dotnetParsing.StringBuilder();
    let quote: number = input.charCodeAt(0);
    for (let i: number = 1; (i < ((input.length - 1) | 0)); (i = ((i + 1) | 0))) {
        let ch: number = input.charCodeAt(i);
        if ((ch === quote)) {
            return "invalid";
        }
        if (((quote === 34) && (ch === 92))) {
            if (((i = ((i + 1) | 0)) === ((input.length - 1) | 0))) {
                return "invalid";
            }
            (ch = ((value2: number) => { if ((value2 === 110)) return 10; if ((value2 === 116)) return 9; if ((value2 === 92)) return 92; if ((value2 === 34)) return 34; if (true) return 0; throw new Error("Switch expression has no matching arm"); })(input.charCodeAt(i)));
            if ((ch === 0)) {
                return "invalid";
            }
        }
        result.Append(String.fromCharCode(ch));
    }
    return result.ToString();
}

const Examples: ([string, string])[] = [["\u0022line\\nnext\u0022", "line\nnext"], ["\u0027line\\nnext\u0027", "line\\nnext"], ["\u0022x\\\u0022y\u0022", "x\u0022y"], ["\u0022x\\k\u0022", "invalid"], ["\u0027\u0027", ""], ["\u0027unterminated", "invalid"], ["\u0022x\u0022\u0022y\u0022", "invalid"]];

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
