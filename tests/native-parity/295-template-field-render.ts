import * as _dotnetParsing from "./support/parsing.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let output: string = Token.Replace(text, (match: _dotnetParsing.Match) => (((value1: string) => { if ((value1 === "name")) return "Twine"; if ((value1 === "year")) return "2026"; if (true) return match.Value; throw new Error("Switch expression has no matching arm"); })(match.Groups[1].Value)));
    let checksum: number = 2166136261;
    for (const unit of codeUnits(output)) {
        (checksum = (Math.imul((((checksum ^ unit) >>> 0)), 16777619) >>> 0));
    }
    return checksum;
}

const Token: _dotnetParsing.Regex = new _dotnetParsing.Regex("\\$\\{([a-z]\u002B)\\}", 1024);

function main(): void {
    let fixtures: (string)[] = ["${name} built in ${year}.", "Hi ${other} - ${name}", "literal ${", "${year}${year}${name}", ""];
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
