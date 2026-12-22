import * as binary from "./support/binary.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function Project(input: string): string {
    let bytes: Uint8Array = binary.hexBytes(input);
    let sum: number = 0;
    while ((bytes.length >= 2)) {
        (sum = ((sum + binary.view(bytes).getUint16(0, false)) >>> 0));
        (bytes = bytes.subarray(2));
    }
    if ((!(bytes.length === 0))) {
        (sum = ((sum + (((bytes[0] >>> 0) << 8) >>> 0)) >>> 0));
    }
    while (((((sum >>> 16) >>> 0)) !== 0)) {
        (sum = (((((sum & 65535) >>> 0)) + (((sum >>> 16) >>> 0))) >>> 0));
    }
    return _dotnetParsing.formatNumber(((((~sum) >>> 0) & 65535)), "X4", 16);
}

const Examples: ([string, string])[] = [["01020304", "FBF9"], ["010203", "FBFD"], ["FFFFFFFF0001", "FFFE"], ["FFFF0001FFFF", "FFFE"], ["FF", "00FF"], ["0000", "FFFF"], ["", "FFFF"]];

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
