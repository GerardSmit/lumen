import * as _dotnetText from "./support/text.ts";

function* select<T, R>(source: Iterable<T>, map: (item: T, i: number) => R): Iterable<R> { let i = 0; for (const item of source) yield map(item, i++); }

function* skip<T>(source: Iterable<T>, count: number): Iterable<T> { for (const item of source) if (count-- <= 0) yield item; }

function Project(input: string): string {
    let fields: (string)[] = _dotnetText.split(input, 124, 0);
    let args: (string)[] = _dotnetText.split(fields[0], 32, 1);
    let result: (string)[] = [];
    for (const arg of args) {
        if ((arg === "%f")) {
            if ((fields.length > 1)) {
                result.push(fields[1]);
            }
        }
        else {
            if ((arg === "%F")) {
                result.push(...Array.from(skip(fields, 1)));
            }
            else {
                if ((arg === "%%")) {
                    result.push("%");
                }
                else {
                    result.push(arg);
                }
            }
        }
    }
    return Array.from(select(result, (item: string) => ((("[" + item) + "]")))).join(";");
}

const Examples: ([string, string])[] = [["edit %f|one file.txt|skip", "[edit];[one file.txt]"], ["edit %F -- %%|one|two words", "[edit];[one];[two words];[--];[%]"], ["edit %F done", "[edit];[done]"], ["edit %f", "[edit]"], ["edit %F|", "[edit];[]"], ["", ""]];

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
