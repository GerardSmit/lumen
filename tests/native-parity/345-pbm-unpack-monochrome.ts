function Run(input: Uint8Array): number {
    let width: number = input[0];
    let height: number = input[1];
    let pitch: number = (((((width + 7) | 0)) / 8) | 0);
    let hash: number = 0;
    for (let y: number = 0; (y < height); (y = ((y + 1) | 0))) {
        let row: Uint8Array = input.subarray(((2 + (Math.imul(y, pitch) | 0)) | 0), (((2 + (Math.imul(y, pitch) | 0)) | 0) + pitch));
        for (let x: number = 0; (x < width); (x = ((x + 1) | 0))) {
            let black: number = ((((((row[((x / 8) | 0)] >> (((7 - ((x % 8) | 0)) | 0))) | 0)) >>> 0) & 1) >>> 0);
            (hash = (((Math.imul(hash, 31) >>> 0) + (((black === 0) ? 255 : 0))) >>> 0));
        }
    }
    return hash;
}

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([8, 2, 128, 127]), new Uint8Array([13, 3, 253, 127, 7, 213, 101, 236]), new Uint8Array([1, 1, 255]), new Uint8Array([3, 4, 155, 42, 255, 64])];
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
