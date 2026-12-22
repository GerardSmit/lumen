import * as _dotnetMemory from "./support/memory.ts";

function Project(input: string): string {
    let result: (string)[] = [];
    let target: string | null = null;
    let source: _dotnetMemory.StringReader = new _dotnetMemory.StringReader(input);
    let line!: string;
    while (((value1: string) => (value1 != null && ((line = value1), true)))(source.ReadLine())) {
        if (((line.length === 0) || (line.charCodeAt(0) === 35))) {
            continue;
        }
        if ((line.charCodeAt(0) === 9)) {
            if (((value2: string) => (value2 === null))(target)) {
                return "invalid";
            }
            result.push(((target + "=") + line.slice(1)));
        }
        else {
            let colon: number = line.indexOf(String.fromCharCode(58));
            if (((colon < 1) || (line.charCodeAt(0) === 32))) {
                return "invalid";
            }
            (target = line.slice(0, colon));
        }
    }
    return Array.from(result).join("|");
}

const Examples: ([string, string])[] = [["build: a\n\tcompile\n\tlink\nclean:\n\trm artifacts", "build=compile|build=link|clean=rm artifacts"], ["make:\n# noop\n\n\tprint", "make=print"], ["\tstandalone", "invalid"], ["target:\n no-tab", "invalid"], ["a: b\nc:\n\thit", "c=hit"], ["", ""]];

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
