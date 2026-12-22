const Width: number = 5;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 1, 1, 1, 3, 2, 6, 9, 7, 7, 7, 7, 1, 7, 8, 8, 9, 5, 5, 8, 8, 1, 11, 10, 12, 3, 12, 7, 9, 4, 10, 4, 10, 8, 3, 12, 1, 3, 5, 2, 5, 7, 9, 9, 3, 1, 6, 4, 2, 2, 6, 10, 12, 6, 3, 2, 6, 6, 7, 7, 6, 4, 10, 7, 7, 3, 4, 9, 7, 3, 5, 1, 5, 3, 8, 7, 11, 7, 7, 7, 3, 7, 1, 5, 7, 5, 1, 3, 2, 8, 12, 8, 6, 1, 2, 1, 3, 7, 5, 8, 2, 2, 12, 4, 10, 10, 7, 6, 1, 9, 7, 8, 4, 10, 12, 6, 10, 5, 4, 3, 4, 12, 12, 3, 3, 5, 6, 4, 10, 1, 4, 11, 2, 4, 4, 4, 10, 9, 5, 11, 4, 3, 11, 6, 9, 1, 6, 11, 1, 10, 7, 6, 8, 4, 5, 1, 5, 7, 6, 12, 2, 4, 1, 6, 4, 10, 1, 10, 9, 7, 11, 10, 2, 2, 12, 6, 5, 4, 3, 5, 7, 5, 3, 5, 7, 3, 11, 9, 9, 4, 8, 4, 2, 5, 3, 4, 12, 1, 10, 7, 4, 5, 7, 5, 9, 2, 12, 3, 7, 11, 4, 2, 11, 10, 4, 12, 2, 12, 4, 6, 1, 1, 9, 7, 5, 4, 2, 6, 5, 8, 3, 5, 8, 12, 4, 11, 4, 11, 3, 1, 9, 6, 7, 11, 12, 5, 4, 10, 11, 1, 11, 9, 6, 7, 10, 3, 7, 10, 11, 3, 7, 10, 3, 10, 3, 1, 12, 2, 8, 8, 10, 12, 12, 5, 7, 3, 12, 9, 8, 12, 10, 8, 2, 3, 2, 9, 7, 10, 5, 4, 8, 12, 6, 7, 12, 2, 10, 7]);

const Expected: Int32Array = new Int32Array([48, 280, 192, 311, 392, 382, 402, 215, 322, 202, 365, 246, 380, 328, 210, 332, 164, 168, 304, 209, 361, 328, 240, 342, 405, 189, 200, 338, 381, 379, 335, 254, 132, 366, 266, 244, 187, 371, 198, 152, 309, 240, 372, 456, 256, 240, 311, 450, 244, 395, 324, 391, 256, 204, 510, 376, 275, 331, 293, 345]);

function Solve(x: Int32Array): number {
    let s: number = ((x[0] + x[1]) | 0);
    let t: number = ((x[2] + x[3]) | 0);
    let den: number = ((s + t) | 0);
    let n: number = (Math.imul(24, ((((Math.imul(s, t) | 0) + (Math.imul(x[4], den) | 0)) | 0))) | 0);
    let q: number = ((n / den) | 0);
    let rem: number = ((n % den) | 0);
    if ((((Math.imul(2, rem) | 0) > den) || ((((Math.imul(2, rem) | 0) === den) && ((((q & 1) | 0)) !== 0))))) {
        (q = ((q + 1) | 0));
    }
    return q;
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
