function Run(input: Uint8Array): number {
    let width: number = input[0];
    let height: number = input[1];
    let pitch: number = ((((((Math.imul(width, 3) | 0) + 3) | 0)) & ((~3) | 0)) | 0);
    let hash: number = 0;
    for (let y: number = ((height - 1) | 0); (y >= 0); (y = ((y - 1) | 0))) {
        let row: Uint8Array = input.subarray(((2 + (Math.imul(y, pitch) | 0)) | 0), (((2 + (Math.imul(y, pitch) | 0)) | 0) + (Math.imul(width, 3) | 0)));
        for (let x: number = 0; (x < row.length); (x = ((x + 3) | 0))) {
            (hash = (((Math.imul(hash, 31) >>> 0) + ((((((row[x] >>> 0) | ((((row[((x + 1) | 0)] >>> 0) << 8) >>> 0))) >>> 0) | ((((row[((x + 2) | 0)] >>> 0) << 16) >>> 0))) >>> 0))) >>> 0));
        }
    }
    return hash;
}

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([4, 3, 9, 40, 71, 102, 133, 164, 195, 226, 1, 32, 63, 94, 125, 156, 187, 218, 249, 24, 55, 86, 117, 148, 179, 210, 241, 16, 47, 78, 109, 140, 171, 202, 233, 8, 39, 70]), new Uint8Array([3, 4, 42, 73, 104, 135, 166, 197, 228, 3, 34, 65, 96, 127, 158, 189, 220, 251, 26, 57, 88, 119, 150, 181, 212, 243, 18, 49, 80, 111, 142, 173, 204, 235, 10, 41, 72, 103, 134, 165, 196, 227, 2, 33, 64, 95, 126, 157, 188, 219]), new Uint8Array([2, 4, 117, 148, 179, 210, 241, 16, 47, 78, 109, 140, 171, 202, 233, 8, 39, 70, 101, 132, 163, 194, 225, 0, 31, 62, 93, 124, 155, 186, 217, 248, 23, 54]), new Uint8Array([1, 1, 77, 108, 139, 170])];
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
