import * as _dotnetText from "./support/text.ts";

function Run(text: string): number {
    let hash: number = 0;
    let inBody: boolean = false;
    let inPart: boolean = false;
    for (const line of _dotnetText.lines(text.slice())) {
        if ((line === "--asset--")) {
            break;
        }
        if ((line === "--asset")) {
            (hash = (((Math.imul(hash, 31) >>> 0) + 1) >>> 0));
            (inPart = true);
            (inBody = false);
        }
        else {
            if (((inPart && (line.length === 0)) && (!inBody))) {
                (inBody = true);
            }
            else {
                if (inBody) {
                    (hash = (((Math.imul(hash, 31) >>> 0) + (line.length >>> 0)) >>> 0));
                }
            }
        }
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["--asset\r\nContent-Type: text/plain\r\n\r\nhello\r\n--asset\r\nContent-Type: image/png\r\n\r\nbytes\r\n--asset--\r\n", "prefix\r\n--asset\r\n\r\none\r\n--asset--\r\n", "--asset--\r\n", "--asset\r\nX-Name: item\r\n\r\n--asset-not-at-start\r\n--asset--"];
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
