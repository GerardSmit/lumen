function Run(input: Uint8Array): number {
    let orientation: number = input[0];
    let width: number = input[1];
    let height: number = input[2];
    let output: Uint8Array = new Uint8Array((Math.imul(width, height) | 0));
    let outputWidth: number = ((orientation >= 5) ? height : width);
    for (let y: number = 0, index: number = 3; (y < height); (y = ((y + 1) | 0))) {
        for (let x: number = 0; (x < width); (x = ((x + 1) | 0)), (index = ((index + 1) | 0))) {
            let col: number = 0;
            let row: number = 0;
            ([col, row] = (((value1: number) => { if ((value1 === 2)) return [((((width - 1) | 0) - x) | 0), y]; if ((value1 === 3)) return [((((width - 1) | 0) - x) | 0), ((((height - 1) | 0) - y) | 0)]; if ((value1 === 4)) return [x, ((((height - 1) | 0) - y) | 0)]; if ((value1 === 5)) return [y, x]; if ((value1 === 6)) return [((((height - 1) | 0) - y) | 0), x]; if ((value1 === 7)) return [((((height - 1) | 0) - y) | 0), ((((width - 1) | 0) - x) | 0)]; if ((value1 === 8)) return [y, ((((width - 1) | 0) - x) | 0)]; if (true) return [x, y]; throw new Error("Switch expression has no matching arm"); })(orientation)).cloneValue());
            (output[((col + (Math.imul(row, outputWidth) | 0)) | 0)] = input[index]);
        }
    }
    let hash: number = 0;
    for (const value of output) {
        (hash = (((Math.imul(hash, 31) >>> 0) + value) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([1, 5, 4, 1, 8, 15, 22, 29, 36, 43, 50, 57, 64, 71, 78, 85, 92, 99, 106, 113, 120, 127, 134]), new Uint8Array([2, 5, 4, 1, 8, 15, 22, 29, 36, 43, 50, 57, 64, 71, 78, 85, 92, 99, 106, 113, 120, 127, 134]), new Uint8Array([3, 5, 4, 1, 8, 15, 22, 29, 36, 43, 50, 57, 64, 71, 78, 85, 92, 99, 106, 113, 120, 127, 134]), new Uint8Array([4, 5, 4, 1, 8, 15, 22, 29, 36, 43, 50, 57, 64, 71, 78, 85, 92, 99, 106, 113, 120, 127, 134]), new Uint8Array([5, 5, 4, 1, 8, 15, 22, 29, 36, 43, 50, 57, 64, 71, 78, 85, 92, 99, 106, 113, 120, 127, 134]), new Uint8Array([6, 5, 4, 1, 8, 15, 22, 29, 36, 43, 50, 57, 64, 71, 78, 85, 92, 99, 106, 113, 120, 127, 134]), new Uint8Array([7, 5, 4, 1, 8, 15, 22, 29, 36, 43, 50, 57, 64, 71, 78, 85, 92, 99, 106, 113, 120, 127, 134]), new Uint8Array([8, 5, 4, 1, 8, 15, 22, 29, 36, 43, 50, 57, 64, 71, 78, 85, 92, 99, 106, 113, 120, 127, 134])];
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
