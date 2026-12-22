import * as _dotnetText from "./support/text.ts";

function Run(text: string): number {
    let joined: string = text.replaceAll("\\\n", () => "");
    let checksum: number = 0;
    for (const line of _dotnetText.split(joined, 10, 0)) {
        (checksum = (((Math.imul(checksum, 37) >>> 0) + (line.length >>> 0)) >>> 0));
    }
    return checksum;
}

function main(): void {
    let fixtures: (string)[] = ["title=hello\\\nworld\nmode=full", "one=two\nthree=four", "left=ab\\\nc\\\nd", "raw=slash\\x\nlast=yes", "", "\\\nx"];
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
