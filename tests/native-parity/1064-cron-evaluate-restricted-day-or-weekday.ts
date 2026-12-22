import * as _dotnetText from "./support/text.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function any<T>(source: Iterable<T>, test: (value: T) => boolean = () => true): boolean { for (const item of source) if (test(item)) return true; return false; }

function* select<T, R>(source: Iterable<T>, map: (item: T, i: number) => R): Iterable<R> { let i = 0; for (const item of source) yield map(item, i++); }

function Match(field: string, value: number): boolean {
    if ((field === "*")) {
        return true;
    }
    if (field.startsWith("*/")) {
        return (((value % _dotnetParsing.parseInteger(field.slice(2), true, 32, false)) | 0) === 0);
    }
    return any(_dotnetText.split(field, 44, 0), (item: string) => ((_dotnetParsing.parseInteger(item, true, 32, false) === value)));
}

function Project(input: string): string {
    let fields: (string)[] = _dotnetText.split(input, 32, 0);
    let values: Int32Array = new Int32Array(Array.from(select(_dotnetText.split(fields[4], 44, 0), (item: string) => (_dotnetParsing.parseInteger(item, true, 32, false)))));
    let monthDay: boolean = Match(fields[2], values[2]);
    let weekDay: boolean = Match(fields[3], values[3]);
    let days: boolean = (((fields[2] === "*") || (fields[3] === "*")) ? (monthDay && weekDay) : (monthDay || weekDay));
    return (((Match(fields[0], values[0]) && Match(fields[1], values[1])) && days) ? "fire" : "wait");
}

const Examples: ([string, string])[] = [["*/15 8,9 1 4 15,8,2,4", "fire"], ["*/15 8,9 1 4 15,9,1,1", "fire"], ["*/15 8,9 1 4 13,9,1,4", "wait"], ["* * * 4 10,1,31,2", "wait"], ["* * 1 4 1,9,2,2", "wait"], ["* * * * 1,1,1,1", "fire"]];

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
