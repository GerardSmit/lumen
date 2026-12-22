function Run(input: Uint8Array): number {
    let width: number = input[0];
    let height: number = input[1];
    let offset: number = 2;
    let pixels: Uint8Array = new Uint8Array((Math.imul(width, height) | 0));
    for (const [x, y, dx, dy] of Passes) {
        for (let row: number = y; (row < height); (row = ((row + dy) | 0))) {
            for (let col: number = x; (col < width); (col = ((col + dx) | 0))) {
                (pixels[(((Math.imul(row, width) | 0) + col) | 0)] = input[(offset++)]);
            }
        }
    }
    let hash: number = 0;
    for (const value of pixels) {
        (hash = (((Math.imul(hash, 31) >>> 0) + value) >>> 0));
    }
    return hash;
}

const Passes: ([number, number, number, number])[] = [[0, 0, 8, 8], [4, 0, 8, 8], [0, 4, 4, 8], [2, 0, 4, 4], [0, 2, 2, 4], [1, 0, 2, 2], [0, 1, 1, 2]];

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([8, 7, 1, 53, 93, 145, 27, 79, 119, 171, 47, 73, 99, 125, 139, 165, 191, 217, 14, 40, 66, 92, 60, 86, 112, 138, 106, 132, 158, 184, 152, 178, 204, 230, 24, 37, 50, 63, 76, 89, 102, 115, 70, 83, 96, 109, 122, 135, 148, 161, 116, 129, 142, 155, 168, 181, 194, 207]), new Uint8Array([4, 5, 1, 93, 27, 119, 47, 73, 14, 40, 60, 86, 106, 132, 24, 37, 50, 63, 70, 83, 96, 109]), new Uint8Array([1, 1, 1]), new Uint8Array([5, 3, 1, 53, 27, 47, 73, 99, 14, 40, 60, 86, 24, 37, 50, 63, 76])];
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
