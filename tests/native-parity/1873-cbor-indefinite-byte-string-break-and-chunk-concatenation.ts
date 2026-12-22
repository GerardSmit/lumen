import * as binary from "./support/binary.ts";

import * as _dotnetMemory from "./support/memory.ts";

function Project(input: string): string {
    let bytes: Uint8Array = binary.hexBytes(input);
    if (((bytes.length === 0) || (bytes[0] !== 95))) {
        return "invalid";
    }
    let buffer: _dotnetMemory.MemoryStream = new _dotnetMemory.MemoryStream();
    for (let offset: number = 1; (offset < bytes.length); ) {
        let tag: number = bytes[(offset++)];
        if ((tag === 255)) {
            return ((offset === bytes.length) ? binary.toHex(buffer.ToArray()) : "invalid");
        }
        if (((((tag >> 5) | 0) !== 2) || ((((tag & 31) | 0)) >= 25))) {
            return "invalid";
        }
        let width: number = ((tag & 31) | 0);
        if (((width === 24) && (offset < bytes.length))) {
            (width = bytes[(offset++)]);
        }
        if ((width > ((bytes.length - offset) | 0))) {
            return "invalid";
        }
        buffer.Write(bytes.subarray(offset, (offset + width)));
        (offset = ((offset + width) | 0));
    }
    return "invalid";
}

const Examples: ([string, string])[] = [["5F4201024100FF", "010200"], ["5F40FF", ""], ["5FFF", ""], ["5F5818010101010101010101010101010101010101010101010101FF", "010101010101010101010101010101010101010101010101"], ["5F4201FF", "invalid"], ["5F4100FF00", "invalid"], ["5F6100FF", "invalid"], ["", "invalid"]];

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
