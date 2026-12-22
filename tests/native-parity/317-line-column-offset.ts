import * as _dotnetText from "./support/text.ts";

function Run(text: string): number {
    let remaining: number = ((text.length / 2) | 0);
    let lineNumber: number = 1;
    for (const line of _dotnetText.lines(text.slice())) {
        if ((remaining <= line.length)) {
            return (((Math.imul(lineNumber, 100) >>> 0) + (remaining >>> 0)) >>> 0);
        }
        (remaining = ((remaining - ((line.length + 1) | 0)) | 0));
        (lineNumber = ((lineNumber + 1) >>> 0));
    }
    return 0;
}

function main(): void {
    let fixtures: (string)[] = ["x\n012345\nz", "plain line", "abc\ndefgh\nxyz", "ab\nc\nq", "", "short\n"];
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
