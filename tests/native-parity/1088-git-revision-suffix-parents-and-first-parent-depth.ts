import * as _dotnetText from "./support/text.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function Project(input: string): string {
    let start: number = _dotnetText.indexOfAny(input, new Uint16Array([94, 126]));
    if ((start < 0)) {
        return input;
    }
    let head: string = input.slice(0, start);
    let result: _dotnetParsing.StringBuilder = new _dotnetParsing.StringBuilder(head);
    for (let i: number = start; (i < input.length); ) {
        let mode: number = input.charCodeAt((i++));
        let from: number = i;
        while (((i < input.length) && (input.charCodeAt(i) >= 48 && input.charCodeAt(i) <= 57))) {
            (i = ((i + 1) | 0));
        }
        if (((i < input.length) && ((value1: number) => !(((value1 === 126) || (value1 === 94))))(input.charCodeAt(i)))) {
            return "invalid";
        }
        let depth: number = ((i === from) ? 1 : _dotnetParsing.parseInteger(input.slice(from, from + ((i - from) | 0)), true, 32, false));
        if ((mode === 126)) {
            for (let j: number = 0; (j < depth); (j = ((j + 1) | 0))) {
                result.Append("/1");
            }
        }
        else {
            if ((depth !== 0)) {
                result.Append(String.fromCharCode(47)).Append(String(depth));
            }
        }
    }
    return result.ToString();
}

const Examples: ([string, string])[] = [["main~2^3", "main/1/1/3"], ["HEAD^3~2", "HEAD/3/1/1"], ["refs/heads/topic~^", "refs/heads/topic/1/1"], ["main~0^0", "main"], ["main^^2", "main/1/2"], ["main^xyz", "invalid"], ["tag", "tag"]];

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
