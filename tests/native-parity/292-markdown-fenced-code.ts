import * as _dotnetText from "./support/text.ts";

function Run(text: string): number {
    let inFence: boolean = false;
    let checksum: number = 0;
    for (const line of _dotnetText.lines(text.slice())) {
        if (line.startsWith("\u0060\u0060\u0060")) {
            (inFence = (!inFence));
        }
        else {
            if (inFence) {
                (checksum = (((Math.imul(checksum, 37) >>> 0) + (line.length >>> 0)) >>> 0));
            }
        }
    }
    return checksum;
}

function main(): void {
    let fixtures: (string)[] = ["Info\n\u0060\u0060\u0060cs\nint x;\n\u0060\u0060\u0060\nrest", "\u0060\u0060\u0060\nline\nline two\n\u0060\u0060\u0060", "null", "\u0060\u0060\u0060json\n{}\n\u0060\u0060\u0060\n\n\u0060\u0060\u0060txt\nlast\n\u0060\u0060\u0060"];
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
