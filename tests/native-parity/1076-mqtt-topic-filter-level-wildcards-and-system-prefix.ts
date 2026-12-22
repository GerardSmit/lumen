import * as _dotnetText from "./support/text.ts";

function Project(input: string): string {
    let pair: (string)[] = _dotnetText.split(input, 124, 0);
    let filter: (string)[] = _dotnetText.split(pair[0], 47, 0);
    let topic: (string)[] = _dotnetText.split(pair[1], 47, 0);
    if ((pair[1].startsWith(String.fromCharCode(36)) && ((value1: string) => ((value1 === "\u002B") || (value1 === "#")))(filter[0]))) {
        return "miss";
    }
    for (let i: number = 0; (i < filter.length); (i = ((i + 1) | 0))) {
        if ((filter[i] === "#")) {
            return ((i === ((filter.length - 1) | 0)) ? "match" : "miss");
        }
        if (((i >= topic.length) || (((filter[i] !== "\u002B") && (filter[i] !== topic[i]))))) {
            return "miss";
        }
    }
    return ((filter.length === topic.length) ? "match" : "miss");
}

const Examples: ([string, string])[] = [["site/\u002B/status|site/room/status", "match"], ["site/\u002B/status|site//status", "match"], ["site/\u002B/status|site/a/b/status", "miss"], ["site/#|site", "match"], ["site/#|site/a/b", "match"], ["#|$SYS/event", "miss"], ["$SYS/\u002B|$SYS/event", "match"], ["x/#/tail|x/y/tail", "miss"]];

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
