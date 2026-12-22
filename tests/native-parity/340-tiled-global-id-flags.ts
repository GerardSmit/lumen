import * as _dotnetText from "./support/text.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function Run(text: string): number {
    let hash: number = 0;
    for (const field of _dotnetText.split(text, 44, 0)) {
        let gid: number = _dotnetParsing.parseInt32(field, false);
        let tile: number = ((gid & 268435455) >>> 0);
        let orientation: number = (((((gid >>> 29) >>> 0)) & 7) >>> 0);
        (hash = (((Math.imul(hash, 31) >>> 0) + ((((((tile << 3) >>> 0)) | orientation) >>> 0))) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["1,2147483649,1073741826,0", "536870915,3221225476,5", "0,0,0,2147483747", "3758096385,1610612739,2147483649"];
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
