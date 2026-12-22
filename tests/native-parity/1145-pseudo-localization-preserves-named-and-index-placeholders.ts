import * as _dotnetParsing from "./support/parsing.ts";

function Project(input: string): string {
    let result: _dotnetParsing.StringBuilder = new _dotnetParsing.StringBuilder("[");
    for (let i: number = 0; (i < input.length); ) {
        if ((input.charCodeAt(i) === 123)) {
            let end: number = input.indexOf(String.fromCharCode(125), ((i + 1) | 0));
            if ((end < 0)) {
                return "invalid";
            }
            result.Append(String(input.slice(i, i + ((((end - i) | 0) + 1) | 0))));
            (i = ((end + 1) | 0));
        }
        else {
            let ch: number = input.charCodeAt((i++));
            result.Append(((value1: number) => { if ((value1 === 97)) return "\u00E1\u00E1"; if ((value1 === 101)) return "\u00E9\u00E9"; if ((value1 === 105)) return "\u00ED\u00ED"; if ((value1 === 111)) return "\u00F3\u00F3"; if ((value1 === 117)) return "\u00FA\u00FA"; if (true) return String.fromCharCode(ch); throw new Error("Switch expression has no matching arm"); })(ch));
        }
    }
    return result.Append(String.fromCharCode(93)).ToString();
}

const Examples: ([string, string])[] = [["Hello {0}", "[H\u00E9\u00E9ll\u00F3\u00F3 {0}]"], ["{value}: unit", "[{value}: \u00FA\u00FAn\u00ED\u00EDt]"], ["a{first}e{second}u", "[\u00E1\u00E1{first}\u00E9\u00E9{second}\u00FA\u00FA]"], ["ab {missing", "invalid"], ["", "[]"]];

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
