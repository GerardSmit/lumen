import * as binary from "./support/binary.ts";

function Run(input: Uint8Array): number {
    let hash: number = 0;
    for (let i: number = 0; (i < input.length); (i = ((i + 4) | 0))) {
        let exponent: number = input[((i + 3) | 0)];
        let scale: number = ((exponent === 0) ? 0 : binary.scaleByPowerOfTwo(1, ((exponent - 128) | 0)));
        for (let channel: number = 0; (channel < 3); (channel = ((channel + 1) | 0))) {
            (hash = (((Math.imul(hash, 31) >>> 0) + (((scale * input[((i + channel) | 0)])) >>> 0)) >>> 0));
        }
    }
    return hash;
}

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([19, 34, 120, 128, 255, 0, 2, 132]), new Uint8Array([230, 200, 101, 126, 203, 222, 255, 127]), new Uint8Array([11, 3, 18, 0, 1, 0, 7, 138]), new Uint8Array([255, 17, 19, 130, 191, 49, 225, 129])];
    let checksum: number = 2166136261;
    for (let rep: number = 0; (rep < 2048); (rep = ((rep + 1) | 0))) {
        for (let i: number = 0; (i < fixtures.length); (i = ((i + 1) | 0))) {
            let input: Uint8Array = fixtures[(((((i + rep) | 0)) % fixtures.length) | 0)];
            (checksum = (Math.imul((((checksum ^ Run(input)) >>> 0)), 16777619) >>> 0));
        }
    }
    console.log(String(checksum));
    return;
}

main();
