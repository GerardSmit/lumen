import * as _dotnetParsing from "./support/parsing.ts";

function Project(input: string): string {
    let field: number = 43;
    let component: number = 58;
    let escape: number = 63;
    let end: number = 39;
    let i: number = 0;
    if ((input.startsWith("UNA") && (input.length >= 9))) {
        (component = input.charCodeAt(3));
        (field = input.charCodeAt(4));
        (escape = input.charCodeAt(6));
        (end = input.charCodeAt(8));
        (i = 9);
    }
    let result: _dotnetParsing.StringBuilder = new _dotnetParsing.StringBuilder();
    for (; (i < input.length); (i = ((i + 1) | 0))) {
        let ch: number = input.charCodeAt(i);
        if ((ch === escape)) {
            if (((i = ((i + 1) | 0)) === input.length)) {
                return "invalid";
            }
            result.Append(String.fromCharCode(input.charCodeAt(i)));
        }
        else {
            result.Append(String.fromCharCode(((ch === field) ? 124 : ((ch === component) ? 47 : ((ch === end) ? 59 : ch)))));
        }
    }
    return result.ToString();
}

const Examples: ([string, string])[] = [["UNH\u002B1\u002BA:B\u0027", "UNH|1|A/B;"], ["TXT\u002BA?\u002BB:C??D\u0027", "TXT|A\u002BB/C?D;"], ["UNA;*.^ !TAG*AB^*CD;EF!", "TAG|AB*CD/EF;"], ["TAG\u002Bbad?", "invalid"], ["EMPTY\u002B\u002B\u0027", "EMPTY||;"], ["", ""]];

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
