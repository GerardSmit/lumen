import * as _dotnetText from "./support/text.ts";

function Run(text: string): number {
    let result: number = 0;
    for (const line of _dotnetText.lines(text.slice())) {
        let depth: number = 0;
        while (((depth < line.length) && (line.charCodeAt(depth) === 35))) {
            (depth = ((depth + 1) | 0));
        }
        if (((((depth >= 1) && (depth <= 6)) && (depth < line.length)) && (line.charCodeAt(depth) === 32))) {
            (result = (((Math.imul(result, 37) >>> 0) + (((((((((Math.imul(depth, 5) | 0) + line.length) | 0) - depth) | 0) - 1) | 0)) >>> 0)) >>> 0));
        }
    }
    return result;
}

function main(): void {
    let fixtures: (string)[] = ["# Chapter\n## Topic\n### Section", "##Invalid\n # Space\n# Valid", "###### Deep\n####### Invalid", "", "# empty?\nParagraph\n## End"];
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
