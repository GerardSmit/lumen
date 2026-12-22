import * as binary from "./support/binary.ts";

function Run(input: Uint8Array): number {
    let a: number = binary.view(input).getUint16(0, true);
    let b: number = binary.view(input.subarray(2)).getUint16(0, true);
    let colors: Uint32Array = new Uint32Array(4);
    (colors[0] = Expand(a));
    (colors[1] = Expand(b));
    (colors[2] = ((a > b) ? Mix(colors[0], colors[1], 2, 1, 3) : Mix(colors[0], colors[1], 1, 1, 2)));
    (colors[3] = ((a > b) ? Mix(colors[0], colors[1], 1, 2, 3) : 0));
    let selectors: number = binary.view(input.subarray(4)).getUint32(0, true);
    let hash: number = 0;
    for (let i: number = 0; (i < 16); (i = ((i + 1) | 0)), (selectors = ((selectors >>> 2) >>> 0))) {
        (hash = (((Math.imul(hash, 31) >>> 0) + colors[((((selectors & 3) >>> 0)) | 0)]) >>> 0));
    }
    return hash;
}

function Expand(packed: number): number {
    let r: number = (((((packed >>> 11) >>> 0)) & 31) >>> 0);
    let g: number = (((((packed >>> 5) >>> 0)) & 63) >>> 0);
    let b: number = ((packed & 31) >>> 0);
    return ((((((4278190080 | ((((((((r << 3) >>> 0) | ((r >>> 2) >>> 0)) >>> 0)) << 16) >>> 0))) >>> 0) | ((((((((g << 2) >>> 0) | ((g >>> 4) >>> 0)) >>> 0)) << 8) >>> 0))) >>> 0) | (((((b << 3) >>> 0) | ((b >>> 2) >>> 0)) >>> 0))) >>> 0);
}

function Mix(a: number, b: number, weightA: number, weightB: number, divisor: number): number {
    let result: number = 4278190080;
    for (let shift: number = 0; (shift < 24); (shift = ((shift + 8) | 0))) {
        (result = ((result | (((((((((Math.imul(((((((a >>> shift) >>> 0)) & 255) >>> 0)), weightA) >>> 0) + (Math.imul(((((((b >>> shift) >>> 0)) & 255) >>> 0)), weightB) >>> 0)) >>> 0)) / divisor) >>> 0)) << shift) >>> 0)) >>> 0));
    }
    return result;
}

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([0, 248, 224, 7, 228, 228, 228, 228]), new Uint8Array([31, 0, 255, 255, 27, 34, 170, 255]), new Uint8Array([27, 84, 11, 45, 12, 76, 108, 149]), new Uint8Array([0, 0, 255, 255, 255, 244, 48, 192])];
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
