import * as _dotnetParsing from "./support/parsing.ts";

function trimNet(text: string): string {
    let start = 0;
    let end = text.length;
    const space = (c: number): boolean =>
        (c >= 9 && c <= 13) || c === 32 || c === 133 || c === 160 || c === 5760 ||
        (c >= 8192 && c <= 8202) || c === 8232 || c === 8233 || c === 8239 ||
        c === 8287 || c === 12288;
    while (start < end && space(text.charCodeAt(start))) start++;
    while (end > start && space(text.charCodeAt(end - 1))) end--;
    return text.slice(start, end);
}

function Project(input: string): string {
    let cells: (string)[] = [];
    let cell: _dotnetParsing.StringBuilder = new _dotnetParsing.StringBuilder();
    let code: boolean = false;
    for (let i: number = 0; (i < input.length); (i = ((i + 1) | 0))) {
        let ch: number = input.charCodeAt(i);
        if ((((ch === 92) && (((i + 1) | 0) < input.length)) && (input.charCodeAt(((i + 1) | 0)) === 124))) {
            cell.Append(String.fromCharCode(124));
            (i = ((i + 1) | 0));
        }
        else {
            if ((ch === 96)) {
                (code = (!code));
                cell.Append(String.fromCharCode(ch));
            }
            else {
                if (((ch === 124) && (!code))) {
                    cells.push(trimNet(cell.ToString()));
                    cell.Clear();
                }
                else {
                    cell.Append(String.fromCharCode(ch));
                }
            }
        }
    }
    cells.push(trimNet(cell.ToString()));
    return Array.from(cells).join(";");
}

const Examples: ([string, string])[] = [["a | b | c", "a;b;c"], ["p\\|q|r", "p|q;r"], ["\u0060a|b\u0060| plain", "\u0060a|b\u0060;plain"], [" a || ", "a;;"], ["", ""]];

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
