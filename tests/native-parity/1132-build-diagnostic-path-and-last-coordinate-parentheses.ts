import * as _dotnetParsing from "./support/parsing.ts";

function* select<T, R>(source: Iterable<T>, map: (item: T, i: number) => R): Iterable<R> { let i = 0; for (const item of source) yield map(item, i++); }

const Diagnostic: _dotnetParsing.Regex = new _dotnetParsing.Regex("\\A(?\u003Cpath\u003E.\u002B)\\((?\u003Cline\u003E[0-9]\u002B),(?\u003Ccolumn\u003E[0-9]\u002B)\\): (?\u003Cseverity\u003Eerror|warning) (?\u003Ccode\u003E[A-Z]\u002B[0-9]\u002B): (?\u003Cmessage\u003E.\u002B)\\z");

function Project(input: string): string {
    let match: _dotnetParsing.Match = Diagnostic.Match(input);
    return (match.Success ? Array.from(select(["path", "line", "column", "severity", "code", "message"], (name: string) => (match.Groups[name].Value))).join("|") : "invalid");
}

const Examples: ([string, string])[] = [["C:\\src(x)\\main.cs(18,2): error CS100: Missing colon", "C:\\src(x)\\main.cs|18|2|error|CS100|Missing colon"], ["/a b/x.cs(7,22): warning CS42: x: y", "/a b/x.cs|7|22|warning|CS42|x: y"], ["x.cs(0,0): error A1: hello", "x.cs|0|0|error|A1|hello"], ["x.cs(2): warning CS2: z", "invalid"], ["x.cs(2,3): info CS2: z", "invalid"], ["", "invalid"]];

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
