import * as _dotnetText from "./support/text.ts";

function Project(input: string): string {
    let tokens: (string)[] = _dotnetText.split(input, 32, 1);
    let i: number = 0;
    function Read(minimum: number): string {
        let left: string = tokens[(i++)];
        if ((left === "(")) {
            (left = Read(1));
            if ((tokens[(i++)] !== ")")) {
                throw new Error();
            }
        }
        if (((i < tokens.length) && (tokens[i] === "WITH"))) {
            (i = ((i + 1) | 0));
            (left = (((("with(" + left) + ",") + tokens[(i++)]) + ")"));
        }
        while ((i < tokens.length)) {
            let op: string = tokens[i];
            let level: number = ((op === "AND") ? 2 : ((op === "OR") ? 1 : 0));
            if ((level < minimum)) {
                break;
            }
            (i = ((i + 1) | 0));
            (left = (((((op.toLowerCase() + "(") + left) + ",") + Read(((level + 1) | 0))) + ")"));
        }
        return left;
    }
    return Read(1);
}

const Examples: ([string, string])[] = [["A OR B AND C", "or(A,and(B,C))"], ["A AND B OR C", "or(and(A,B),C)"], ["A WITH plus AND B", "and(with(A,plus),B)"], ["( A OR B ) AND C", "and(or(A,B),C)"], ["A OR B OR C", "or(or(A,B),C)"], ["A", "A"]];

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
