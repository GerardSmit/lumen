import * as _dotnetText from "./support/text.ts";

function Project(input: string): string {
    let fields: (string)[] = _dotnetText.split(input, 124, 0);
    let path: string = fields[0];
    let indent: string | null = null;
    let active: boolean = true;
    for (const row of fields.slice(1)) {
        if ((row.startsWith("[*.") && row.endsWith(String.fromCharCode(93)))) {
            (active = path.endsWith(row.slice(2, (row.length - 1))));
        }
        else {
            if ((row.startsWith("indent_style=") && active)) {
                let value: string = row.slice(13);
                (indent = ((value === "unset") ? null : value));
            }
        }
    }
    return (indent ?? "-");
}

const Examples: ([string, string])[] = [["a.cs|indent_style=space|[*.cs]|indent_style=tab", "tab"], ["a.txt|indent_style=space|[*.cs]|indent_style=tab", "space"], ["a.cs|indent_style=space|[*.cs]|indent_style=unset", "-"], ["a.cs|[*.cs]|indent_style=space|[*.css]|indent_style=tab", "space"], ["a.cs", "-"]];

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
