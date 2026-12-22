import * as _dotnetParsing from "./support/parsing.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Enabled(output: _dotnetParsing.StringBuilder, value: number): void {
    output.Append(String(value));
}

function Disabled(output: _dotnetParsing.StringBuilder, value: number): void {
    output.Append(String(value));
}

function Project(input: string): string {
    let count: number = 0;
    let output: _dotnetParsing.StringBuilder = new _dotnetParsing.StringBuilder();
    for (const op of codeUnits(input)) {
        function Probe(): number {
            (count = ((count + 1) | 0));
            return count;
        }
        if ((op === 89)) {
            Enabled(output, Probe());
        }
        else {
            Disabled(output, Probe());
        }
    }
    return output.Append(String.fromCharCode(58)).Append(String(count)).ToString();
}

const Examples: ([string, string])[] = [["YNY", "12:2"], ["NNN", ":0"], ["YYY", "123:3"], ["NYN", "1:1"], ["", ":0"]];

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
