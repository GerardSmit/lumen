const Width: number = 7;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 2, 2, 2, 2, 2, 2, 5, 0, 1, 1, 2, 0, 2, 5, 2, 1, 0, 2, 2, 2, 4, 1, 1, 2, 0, 2, 0, 6, 2, 2, 1, 2, 1, 0, 6, 0, 2, 0, 2, 2, 1, 6, 0, 1, 2, 0, 0, 0, 0, 2, 0, 1, 1, 1, 1, 6, 0, 1, 0, 0, 2, 0, 6, 1, 0, 0, 1, 0, 1, 5, 1, 2, 0, 2, 1, 0, 0, 2, 2, 1, 2, 1, 2, 0, 0, 2, 1, 2, 0, 2, 4, 0, 1, 2, 0, 2, 2, 4, 2, 1, 0, 0, 2, 1, 4, 1, 0, 0, 1, 2, 2, 2, 2, 2, 1, 2, 0, 2, 4, 2, 0, 2, 2, 1, 0, 0, 2, 1, 2, 0, 1, 2, 0, 0, 0, 1, 1, 2, 0, 4, 0, 2, 1, 0, 1, 0, 5, 0, 2, 1, 1, 2, 0, 4, 1, 2, 0, 0, 0, 2, 3, 0, 2, 1, 1, 2, 2, 2, 2, 0, 0, 0, 1, 1, 4, 1, 0, 0, 2, 2, 0, 2, 0, 1, 0, 2, 1, 2, 3, 1, 2, 1, 2, 1, 0, 2, 2, 2, 1, 1, 1, 0, 3, 0, 1, 0, 0, 1, 1, 1, 2, 0, 0, 2, 0, 1, 4, 0, 0, 2, 0, 1, 1, 3, 1, 0, 1, 1, 2, 0, 5, 1, 0, 2, 2, 0, 1, 2, 1, 1, 2, 2, 2, 0, 5, 2, 1, 1, 1, 2, 2, 5, 1, 1, 1, 2, 0, 2, 1, 0, 0, 0, 2, 0, 2, 0, 2, 1, 2, 0, 0, 2, 3, 2, 0, 0, 2, 1, 1, 3, 2, 0, 0, 0, 2, 2, 4, 1, 1, 2, 0, 2, 0, 6, 2, 0, 1, 2, 2, 0, 2, 2, 2, 0, 2, 2, 0, 1, 2, 0, 0, 2, 0, 0, 0, 1, 1, 0, 2, 1, 2, 6, 0, 1, 1, 0, 0, 0, 5, 2, 1, 0, 0, 2, 0, 0, 2, 2, 2, 2, 2, 1, 1, 1, 0, 0, 1, 0, 0, 2, 2, 2, 1, 0, 2, 2, 5, 0, 1, 1, 0, 1, 1, 4, 0, 2, 0, 2, 0, 1, 3, 1, 1, 2, 1, 2, 2, 2, 0, 1, 2, 1, 2, 0, 3, 2, 1, 1, 1, 1, 0, 0]);

const Expected: Int32Array = new Int32Array([3, 96, 1056, 426, 387, 981, 1105, 1344, 3, 255, 381, 96, 3, 3, 240, 332, 176, 36, 289, 3, 3, 93, 304, 176, 79, 41, 131, 28, 79, 27, 48, 6, 171, 48, 189, 28, 585, 656, 11, 3, 96, 69, 357, 981, 36, 13, 3, 1127, 96, 3, 15, 12, 932, 48, 69, 48, 75, 3]);

function Solve(x: Int32Array): number {
    let a: number = 0;
    let b: number = 0;
    let c: number = 1;
    for (let step: number = 1; (step <= x[6]); (step = ((step + 1) | 0))) {
        let previous: Int32Array = new Int32Array(3);
        (previous[0] = a);
        (previous[1] = b);
        (previous[2] = c);
        (a = ((previous[x[0]] + previous[x[1]]) | 0));
        (b = ((previous[x[2]] + previous[x[3]]) | 0));
        (c = ((((previous[x[4]] + previous[x[5]]) | 0) + (((1 << step) | 0))) | 0));
    }
    return ((((a + (Math.imul(2, b) | 0)) | 0) + (Math.imul(3, c) | 0)) | 0);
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
