const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([3, 0, 17, 3, 1, 17, 3, 2, 17, 3, 3, 17, 3, 4, 17, 3, 5, 17, 3, 6, 17, 3, 7, 17, 3, 8, 17, 3, 9, 17, 3, 10, 17, 3, 11, 17, 3, 12, 17, 3, 13, 17, 3, 14, 17, 3, 15, 17, 3, 16, 17, 4, 6, 11, 3, 8, 11, 3, 5, 11, 4, 2, 11, 8, 6, 11, 8, 7, 11, 9, 7, 11, 8, 1, 11, 1, 1, 11, 9, 7, 13, 11, 7, 13, 7, 3, 13, 5, 6, 13, 7, 8, 13, 6, 9, 13, 11, 0, 13, 12, 1, 13, 10, 10, 13, 4, 11, 17, 16, 0, 17, 8, 7, 17, 1, 4, 17, 6, 1, 17, 8, 9, 17, 9, 7, 17, 14, 10, 17, 15, 6, 17, 18, 12, 19, 3, 8, 19, 11, 9, 19, 13, 14, 19, 14, 14, 19, 14, 0, 19, 2, 11, 19, 18, 14, 19, 4, 1, 19, 2, 3, 23, 9, 18, 23, 2, 8, 23, 15, 6, 23, 6, 14, 23, 6, 1, 23, 5, 21, 23, 21, 11, 23, 11, 18, 23, 26, 4, 29, 13, 2, 29, 11, 5, 29, 9, 28, 29, 22, 26, 29, 1, 1, 29, 2, 5, 29, 14, 5, 29, 23, 9, 29, 16, 24, 31, 25, 27, 31, 15, 25, 31, 19, 8, 31, 24, 23, 31, 18, 29, 31, 9, 21, 31, 21, 7, 31, 4, 12, 31]);

const Expected: Int32Array = new Int32Array([((-1) | 0), 0, 14, 1, 12, 5, 15, 11, 10, 2, 3, 7, 13, 4, 9, 6, 8, ((-1) | 0), ((-1) | 0), 3, ((-1) | 0), 3, 9, ((-1) | 0), 0, 0, ((-1) | 0), 5, 8, ((-1) | 0), 9, 4, ((-1) | 0), 0, 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 0, 5, ((-1) | 0), 11, ((-1) | 0), ((-1) | 0), 3, ((-1) | 0), 5, 1, ((-1) | 0), 12, ((-1) | 0), 0, 8, 10, 3, 14, ((-1) | 0), 0, 13, 21, 16, 6, ((-1) | 0), 2, 7, ((-1) | 0), 0, 22, 6, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 3, 9, ((-1) | 0), ((-1) | 0), 2, ((-1) | 0)]);

function Solve(x: Int32Array): number {
    let p: number = x[2];
    let g: number = x[0];
    let h: number = x[1];
    let width: number = 1;
    if ((h === 0)) {
        return ((-1) | 0);
    }
    while (((Math.imul(width, width) | 0) < p)) {
        (width = ((width + 1) | 0));
    }
    let babies: Int32Array = new Int32Array(32);
    for (let i: number = 0; (i < p); (i = ((i + 1) | 0))) {
        (babies[i] = ((-1) | 0));
    }
    let a: number = 1;
    for (let j: number = 0; (j < width); (j = ((j + 1) | 0))) {
        if ((babies[a] < 0)) {
            (babies[a] = j);
        }
        (a = (((Math.imul(a, g) | 0) % p) | 0));
    }
    let inverse: number = 1;
    for (let i: number = 0; (i < ((p - 2) | 0)); (i = ((i + 1) | 0))) {
        (inverse = (((Math.imul(inverse, a) | 0) % p) | 0));
    }
    for (let i: number = 0; (i < width); (i = ((i + 1) | 0))) {
        if ((babies[h] >= 0)) {
            return (((Math.imul(i, width) | 0) + babies[h]) | 0);
        }
        (h = (((Math.imul(h, inverse) | 0) % p) | 0));
    }
    return ((-1) | 0);
}

function main(): void {
    let checksum: number = 2166136261;
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        for (let i: number = 0; (i < Expected.length); (i = ((i + 1) | 0))) {
            let result: number = Solve(Inputs.subarray((Math.imul(i, Width) | 0), ((Math.imul(i, Width) | 0) + Width)));
            if ((result !== Expected[i])) {
                console.error(("" + "Fixture " + String(i) + " expected " + String(Expected[i]) + " but got " + String(result) + "."));
                throw new Error("Main returned " + 1);
            }
            (checksum = (Math.imul((((checksum ^ (result >>> 0)) >>> 0)), 16777619) >>> 0));
        }
    }
    console.log(String(checksum));
    return;
}

main();
