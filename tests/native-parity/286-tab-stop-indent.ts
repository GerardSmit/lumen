import * as _dotnetText from "./support/text.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let sum: number = 0;
    for (const line of _dotnetText.lines(text.slice())) {
        let column: number = 0;
        for (const character of codeUnits(line)) {
            if ((character === 32)) {
                (column = ((column + 1) >>> 0));
            }
            else {
                if ((character === 9)) {
                    (column = ((column + ((4 - ((column % 4) >>> 0)) >>> 0)) >>> 0));
                }
                else {
                    break;
                }
            }
        }
        (sum = (((Math.imul(sum, 31) >>> 0) + column) >>> 0));
    }
    return sum;
}

function main(): void {
    let fixtures: (string)[] = [" \t  payload", "\t\tone\n  two\n   \tthree", "x\n \ny", "  \t\t", ""];
    let checksum: number = 2166136261;
    for (let rep: number = 0; (rep < 1024); (rep = ((rep + 1) | 0))) {
        for (let i: number = 0; (i < fixtures.length); (i = ((i + 1) | 0))) {
            let input: string = fixtures[(((((i + rep) | 0)) % fixtures.length) | 0)];
            (checksum = (Math.imul((((checksum ^ Run(input)) >>> 0)), 16777619) >>> 0));
        }
    }
    console.log(String(checksum));
    return;
}

main();
