import * as _dotnetParsing from "./support/parsing.ts";

function* range(start: number, count: number): Iterable<number> { for (let i = 0; i < count; i++) yield start + i; }

function* select<T, R>(source: Iterable<T>, map: (item: T, i: number) => R): Iterable<R> { let i = 0; for (const item of source) yield map(item, i++); }

function Project(input: string): string {
    let count: number = _dotnetParsing.parseInteger(input.slice(2), true, 32, false);
    let callbacks: (() => number)[] = [];
    if ((input.charCodeAt(0) === 70)) {
        for (let i: number = 0; (i < count); (i = ((i + 1) | 0))) {
            callbacks.push(() => (i));
        }
    }
    else {
        if ((input.charCodeAt(0) === 76)) {
            for (let i: number = 0; (i < count); (i = ((i + 1) | 0))) {
                let local: number = i;
                callbacks.push(() => (local));
            }
        }
        else {
            for (const i of range(0, count)) {
                callbacks.push(() => (i));
            }
        }
    }
    callbacks.reverse();
    return Array.from(select(callbacks, (callback: () => number) => (callback()))).join(",");
}

const Examples: ([string, string])[] = [["F|4", "4,4,4,4"], ["L|4", "3,2,1,0"], ["E|3", "2,1,0"], ["F|1", "1"], ["L|1", "0"], ["F|0", ""], ["E|0", ""]];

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
