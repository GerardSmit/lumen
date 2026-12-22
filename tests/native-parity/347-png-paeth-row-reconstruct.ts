function Run(input: Uint8Array): number {
    let bytesPerPixel: number = input[0];
    let width: number = (((((input.length - 1) | 0)) / 2) | 0);
    let previous: Uint8Array = input.subarray(1, (1 + width));
    let delta: Uint8Array = input.subarray((((1 + width) | 0)));
    let row: Uint8Array = new Uint8Array(width);
    let hash: number = 0;
    for (let i: number = 0; (i < width); (i = ((i + 1) | 0))) {
        let left: number = ((i >= bytesPerPixel) ? row[((i - bytesPerPixel) | 0)] : 0);
        let up: number = previous[i];
        let corner: number = ((i >= bytesPerPixel) ? previous[((i - bytesPerPixel) | 0)] : 0);
        let estimate: number = ((((left + up) | 0) - corner) | 0);
        let a: number = (Math.abs(((estimate - left) | 0)) | 0);
        let b: number = (Math.abs(((estimate - up) | 0)) | 0);
        let c: number = (Math.abs(((estimate - corner) | 0)) | 0);
        let predictor: number = (((a <= b) && (a <= c)) ? left : ((b <= c) ? up : corner));
        (row[i] = ((((delta[i] + predictor) | 0)) & 255));
        (hash = (((Math.imul(hash, 31) >>> 0) + row[i]) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([3, 3, 35, 129, 29, 247, 15, 101, 249, 203, 219, 41, 181, 127, 135, 205, 81, 19, 19, 81, 205, 135, 127, 181, 41, 219, 203, 249, 101, 15, 247]), new Uint8Array([4, 84, 116, 210, 110, 72, 96, 182, 74, 28, 44, 122, 6, 208, 216, 30, 162, 100, 100, 162, 30, 216, 208, 6, 122, 44, 28, 74, 182, 96, 72, 110, 210, 116, 84, 114, 206, 104, 64, 86, 170]), new Uint8Array([1, 87, 119, 213, 113, 75, 99, 185, 77, 31, 47, 125, 9, 211, 219, 33, 165, 103, 103, 165, 33, 219, 211, 9, 125, 47, 31, 77, 185, 99, 75, 113, 213, 119, 87]), new Uint8Array([2, 39, 71, 165, 65, 27, 51, 137, 29]), new Uint8Array([1, 2, 3, 254, 9]), new Uint8Array([1, 2, 0, 1, 9])];
    if (((Run(fixtures[4]) !== 9) || (Run(fixtures[5]) !== 102))) {
        throw new Error("Main returned " + 1);
    }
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
