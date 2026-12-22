import * as binary from "./support/binary.ts";

function Run(input: Uint8Array): number {
    let count: number = input[0];
    let stride: number = input[1];
    let offset: number = input[2];
    let hash: number = 0;
    for (let i: number = 0; (i < count); (i = ((i + 1) | 0))) {
        let vector: Uint8Array = input.subarray(((((3 + (Math.imul(i, stride) | 0)) | 0) + offset) | 0), (((((3 + (Math.imul(i, stride) | 0)) | 0) + offset) | 0) + 6));
        for (let axis: number = 0; (axis < 6); (axis = ((axis + 2) | 0))) {
            (hash = (((Math.imul(hash, 31) >>> 0) + (binary.view(vector.subarray(axis)).getInt16(0, true) >>> 0)) >>> 0));
        }
    }
    return hash;
}

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([5, 8, 2, 1, 32, 63, 94, 125, 156, 187, 218, 249, 24, 55, 86, 117, 148, 179, 210, 241, 16, 47, 78, 109, 140, 171, 202, 233, 8, 39, 70, 101, 132, 163, 194, 225, 0, 31, 62, 93, 124, 155, 186]), new Uint8Array([2, 12, 4, 9, 40, 71, 102, 133, 164, 195, 226, 1, 32, 63, 94, 125, 156, 187, 218, 249, 24, 55, 86, 117, 148, 179, 210]), new Uint8Array([1, 8, 0, 30, 61, 92, 123, 154, 185, 216, 247]), new Uint8Array([4, 10, 4, 3, 34, 65, 96, 127, 158, 189, 220, 251, 26, 57, 88, 119, 150, 181, 212, 243, 18, 49, 80, 111, 142, 173, 204, 235, 10, 41, 72, 103, 134, 165, 196, 227, 2, 33, 64, 95, 126, 157, 188])];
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
