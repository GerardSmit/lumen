import * as _dotnetMemory from "./support/memory.ts";

function Project(input: string): string {
    let source: _dotnetMemory.StringReader = new _dotnetMemory.StringReader(input);
    let emitted: (string)[] = [];
    let data: (string)[] = [];
    let id: string = "";
    let line!: string;
    while (((value1: string) => (value1 != null && ((line = value1), true)))(source.ReadLine())) {
        if ((line.length === 0)) {
            if ((data.length !== 0)) {
                emitted.push(((id + "=") + Array.from(data).join("/")));
            }
            (data.length = 0);
            continue;
        }
        let split: number = line.indexOf(String.fromCharCode(58));
        let name: string = ((split < 0) ? line : line.slice(0, split));
        let value: string = ((split < 0) ? "" : line.slice((((split + 1) | 0))));
        if (value.startsWith(String.fromCharCode(32))) {
            (value = value.slice(1));
        }
        if ((name === "id")) {
            (id = value);
        }
        if ((name === "data")) {
            data.push(value);
        }
    }
    return Array.from(emitted).join("|");
}

const Examples: ([string, string])[] = [["id: 42\ndata:a\ndata: b\n\n:note\ndata:c\n\n", "42=a/b|42=c"], ["id:first\n\nid:\ndata: z\n\n", "=z"], ["data:\n\n", "="], ["id:hi\ndata: pending\n", ""], ["data:  spaces\n\n", "= spaces"], ["", ""]];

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
