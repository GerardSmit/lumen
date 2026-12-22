function Run(input: Uint8Array): number {
    let width: number = input[0];
    let height: number = input[1];
    let pixels: Uint8Array = input.subarray(2);
    let left: number = width;
    let top: number = height;
    let right: number = ((-1) | 0);
    let bottom: number = ((-1) | 0);
    for (let y: number = 0; (y < height); (y = ((y + 1) | 0))) {
        let row: Uint8Array = pixels.subarray((Math.imul(y, width) | 0), ((Math.imul(y, width) | 0) + width));
        let first: number = row.findIndex(value => value !== (0 & 255));
        if ((first < 0)) {
            continue;
        }
        (left = (Math.min(left, first) | 0));
        (right = (Math.max(right, row.findLastIndex(value => value !== (0 & 255))) | 0));
        (top = (Math.min(top, y) | 0));
        (bottom = y);
    }
    return ((right < 0) ? 0 : ((((((((left + (Math.imul(top, 64) | 0)) | 0) + (Math.imul((((right + 1) | 0)), 4096) | 0)) | 0) + (Math.imul((((bottom + 1) | 0)), 262144) | 0)) | 0)) >>> 0));
}

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([6, 4, 0, 2, 3, 0, 5, 0, 7, 0, 9, 0, 11, 12, 0, 14, 0, 16, 0, 18, 0, 20, 21, 22, 23, 0]), new Uint8Array([7, 3, 0, 9, 0, 11, 0, 13, 14, 0, 16, 0, 18, 0, 20, 0, 22, 23, 24, 25, 0, 27, 0]), new Uint8Array([4, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), new Uint8Array([5, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 16, 29, 0, 0, 255, 255, 0]), new Uint8Array([3, 4, 0, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])];
    if ((Run(fixtures[4]) !== 528448)) {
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
