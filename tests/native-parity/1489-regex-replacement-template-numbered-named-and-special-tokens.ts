import * as _dotnetParsing from "./support/parsing.ts";

const Pair: _dotnetParsing.Regex = new _dotnetParsing.Regex("(?\u003Cword\u003E[A-Z]\u002B)=(?\u003Cnum\u003E[0-9]\u002B)");

function Project(input: string): string {
    let delimiter: number = input.indexOf(String.fromCharCode(124));
    return Pair.Replace(input.slice(0, delimiter), input.slice((((delimiter + 1) | 0))));
}

const Examples: ([string, string])[] = [["A=12 B=3|${num}-${word}", "12-A 3-B"], ["ITEM=0 test|[$\u0026]", "[ITEM=0] test"], ["X=8|$$:$2/$1", "$:8/X"], ["x=3|$\u0026", "x=3"], ["X=4|", ""], ["X=4|$99", "$99"]];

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
