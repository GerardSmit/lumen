import * as _dotnetParsing from "./support/parsing.ts";

function Project(input: string): string {
    return _dotnetParsing.formatNumber(_dotnetParsing.parseInteger(input, true, 32, false), "B8", 32);
}

const Examples: ([string, string])[] = [["0", "00000000"], ["3", "00000011"], ["256", "100000000"], ["-1", "11111111111111111111111111111111"], ["-2147483648", "10000000000000000000000000000000"]];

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
