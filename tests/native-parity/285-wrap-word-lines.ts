import * as _dotnetText from "./support/text.ts";

function Run(text: string): number {
    let used: number = 0;
    let lines: number = 0;
    for (const word of _dotnetText.split(text, 32, 1)) {
        if (((used === 0) || (((((used + 1) | 0) + word.length) | 0) > 10))) {
            (lines = ((lines + 1) >>> 0));
            (used = word.length);
        }
        else {
            (used = ((used + ((1 + word.length) | 0)) | 0));
        }
    }
    return lines;
}

function main(): void {
    let fixtures: (string)[] = ["", "one x nine abnormallylongword green", "   a     b c  defg hi", "four eight ninexx", "visible invalid indicator"];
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
