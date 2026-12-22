import * as binary from "./support/binary.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function Project(input: string): string {
    let bytes: Uint8Array = binary.hexBytes(input);
    let text: (string)[] = [];
    for (let i: number = 0; (i < bytes.length); ) {
        let head: number = bytes[(i++)];
        let width: number = (((value1: number) => ((value1 >= 1) && (value1 <= 127)))(head) ? 0 : (((value2: number) => ((value2 >= 192) && (value2 <= 223)))(head) ? 1 : (((value3: number) => ((value3 >= 224) && (value3 <= 239)))(head) ? 2 : ((-1) | 0))));
        if (((width < 0) || (width > ((bytes.length - i) | 0)))) {
            return "invalid";
        }
        let cp: number = ((width === 0) ? head : ((head & (((127 >> (((width + 1) | 0))) | 0))) | 0));
        for (let j: number = 0; (j < width); (j = ((j + 1) | 0))) {
            let next: number = bytes[(i++)];
            if (((((next & 192) | 0)) !== 128)) {
                return "invalid";
            }
            (cp = (((((cp << 6) | 0)) | (((next & 63) | 0))) | 0));
        }
        if ((((width === 1) && ((value4: number) => ((value4 > 0) && (value4 < 128)))(cp)) || ((width === 2) && (cp < 2048)))) {
            return "invalid";
        }
        text.push(_dotnetParsing.formatNumber(cp, "X4", 32));
    }
    return Array.from(text).join("-");
}

const Examples: ([string, string])[] = [["41C08042", "0041-0000-0042"], ["EDA0BEEDB68A", "D83E-DD8A"], ["C3A9", "00E9"], ["00", "invalid"], ["C081", "invalid"], ["C3", "invalid"], ["F09FA68A", "invalid"], ["", ""]];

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
