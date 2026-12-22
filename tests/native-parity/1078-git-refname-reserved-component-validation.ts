import * as _dotnetText from "./support/text.ts";

function all<T>(source: Iterable<T>, test: (value: T) => boolean): boolean { for (const item of source) if (!test(item)) return false; return true; }

function any<T>(source: Iterable<T>, test: (value: T) => boolean = () => true): boolean { for (const item of source) if (test(item)) return true; return false; }

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Project(input: string): string {
    if ((((((!input.includes(String.fromCharCode(47))) || input.endsWith(String.fromCharCode(46))) || input.includes("..")) || input.includes("@{")) || any(codeUnits(input), (ch: number) => ((((ch <= 32) || (ch === 127)) || "~^:?*[\\".includes(String.fromCharCode(ch))))))) {
        return "invalid";
    }
    return (all(_dotnetText.split(input, 47, 0), (part: string) => ((((part.length !== 0) && (!part.startsWith(String.fromCharCode(46)))) && (!part.endsWith(".lock"))))) ? "valid" : "invalid");
}

const Examples: ([string, string])[] = [["refs/heads/main", "valid"], ["feature/base-2", "valid"], ["refs/.git/x", "invalid"], ["refs/a.lock/b", "invalid"], ["refs/heads/a..b", "invalid"], ["refs//x", "invalid"], ["refs/a@{b", "invalid"], ["refs/name.", "invalid"], ["topic", "invalid"], ["refs/with space", "invalid"]];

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
