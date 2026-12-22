import * as _dotnetText from "./support/text.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function Run(text: string): number {
    let inSection: boolean = false;
    for (const line of _dotnetText.lines(text.slice())) {
        if (((!(line.length === 0)) && (line.charCodeAt(0) === 91))) {
            (inSection = (line === "[video]"));
        }
        else {
            if ((inSection && line.startsWith("width="))) {
                return _dotnetParsing.parseInt32(line.slice(6), false);
            }
        }
    }
    return 0;
}

function main(): void {
    let fixtures: (string)[] = ["[video]\nwidth=1280\n[network]\nwidth=500\n", "[net]\nwidth=800\n[video]\nheight=400\n", "[video]\n; fallback\nwidth=640\n", "[Video]\nwidth=320", "[video]\nwidth=32"];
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
