import * as _dotnetText from "./support/text.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function* select<T, R>(source: Iterable<T>, map: (item: T, i: number) => R): Iterable<R> { let i = 0; for (const item of source) yield map(item, i++); }

class Item {
    Value: number = value;
}

function Project(input: string): string {
    let f: Int32Array = new Int32Array(Array.from(select(_dotnetText.split(input, 44, 0), (s: string) => (_dotnetParsing.parseInteger(s, true, 32, false)))));
    let original: (Item)[] = [new Item(f[0]), new Item(f[1]), new Item(f[2])];
    let snapshot: (Item)[] = original.slice();
    (original[f[3]].Value = ((original[f[3]].Value + f[4]) | 0));
    (original[f[5]] = new Item(f[6]));
    return ((Array.from(select(original, (item: Item) => (item.Value))).join(",") + "|") + Array.from(select(snapshot, (item: Item) => (item.Value))).join(","));
}

const Examples: ([string, string])[] = [["1,2,3,1,7,2,8", "1,9,8|1,9,3"], ["-1,4,0,0,-1,0,17", "17,4,0|-2,4,0"], ["5,9,7,2,-4,1,-1", "5,-1,3|5,9,3"]];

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
