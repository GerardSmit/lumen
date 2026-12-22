import * as _dotnetParsing from "./support/parsing.ts";

function Run(text: string): number {
    let value: number = _dotnetParsing.parseInt32(text, false);
    let suffix: string = (((value1: number) => (((value1 === 11) || (value1 === 12)) || (value1 === 13)))(((value % 100) >>> 0)) ? "th" : ((value2: number) => { if ((value2 === 1)) return "st"; if ((value2 === 2)) return "nd"; if ((value2 === 3)) return "rd"; if (true) return "th"; throw new Error("Switch expression has no matching arm"); })((((value % 10) >>> 0))));
    return (((((Math.imul(value, 127) >>> 0) + (Math.imul(suffix.charCodeAt(0), 5) >>> 0)) >>> 0) + suffix.charCodeAt(1)) >>> 0);
}

function main(): void {
    let fixtures: (string)[] = ["1", "2", "3", "4", "11", "12", "13", "21", "102", "213", "5123", "0"];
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
