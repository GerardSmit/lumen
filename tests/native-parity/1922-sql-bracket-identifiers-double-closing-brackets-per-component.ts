import * as _dotnetText from "./support/text.ts";

function any<T>(source: Iterable<T>, test: (value: T) => boolean = () => true): boolean { for (const item of source) if (test(item)) return true; return false; }

function* select<T, R>(source: Iterable<T>, map: (item: T, i: number) => R): Iterable<R> { let i = 0; for (const item of source) yield map(item, i++); }

function Project(input: string): string {
    let parts: (string)[] = _dotnetText.split(input, 124, 0);
    if (any(parts, (part: string) => (((part.length === 0) || (part.length > 128))))) {
        return "invalid";
    }
    return Array.from(select(parts, (part: string) => ((("[" + part.replaceAll("]", () => "]]")) + "]")))).join(".");
}

const Examples: ([string, string])[] = [["db|schema|table", "[db].[schema].[table]"], ["weird]name|column", "[weird]]name].[column]"], ["has.dot|x y", "[has.dot].[x y]"], ["]|[", "[]]].[[]"], ["x|", "invalid"], ["", "invalid"], ["xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx", "invalid"]];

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
