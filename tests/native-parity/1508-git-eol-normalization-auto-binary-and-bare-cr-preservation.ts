import * as binary from "./support/binary.ts";

function Project(input: string): string {
    let bytes: Uint8Array = binary.hexBytes(input.slice(2));
    if (((input.charCodeAt(0) === 78) || ((input.charCodeAt(0) === 65) && bytes.subarray().includes((0 & 255))))) {
        return input.slice(2);
    }
    let output: (number)[] = [];
    for (let i: number = 0; (i < bytes.length); (i = ((i + 1) | 0))) {
        if ((((bytes[i] !== 13) || (((i + 1) | 0) === bytes.length)) || (bytes[((i + 1) | 0)] !== 10))) {
            output.push(bytes[i]);
        }
    }
    return binary.toHex(new Uint8Array(output));
}

const Examples: ([string, string])[] = [["A|410D0A42", "410A42"], ["A|41000D0A42", "41000D0A42"], ["Y|41000D0A42", "41000A42"], ["Y|410D420D", "410D420D"], ["N|410D0A42", "410D0A42"], ["Y|0D0A0D0A0A", "0A0A0A"], ["A|", ""]];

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
