const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 1, 4, 5, 12, 4, 7, 3, 15, 4, 255, 8, 63, 9, 414, 4, 44, 4, 190, 3, 340, 4, 429, 5, 115, 7, 14, 9, 310, 1, 486, 8, 24, 9, 394, 3, 146, 4, 222, 5, 148, 7, 361, 9, 27, 1, 394, 6, 150, 7, 390, 9, 194, 6, 315, 8, 137, 0, 167, 9, 81, 2, 234, 0, 265, 7, 435, 8, 18, 6, 121, 9, 185, 2, 417, 9, 135, 0, 440, 4, 156, 3, 30, 8, 57, 6, 214, 8, 215, 8, 248, 9, 5, 4, 90, 3, 304, 2, 418, 6, 168, 4, 177, 2, 39, 4, 142, 2, 180, 7, 417, 6, 328, 9, 100, 3, 94, 1, 205, 7, 297, 7, 434, 0, 113, 0, 401, 1, 110, 9, 293, 8, 37, 8, 406, 8, 288, 0, 243, 4, 363, 1, 330, 2, 296, 3]);

const Expected: Int32Array = new Int32Array([0, 1, 449, ((-2) | 0), ((-2) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), 106, 23, ((-2) | 0), 19629, 1, ((-2) | 0), 137943, 15, 64, ((-1) | 0), 3193, ((-2) | 0), ((-2) | 0), 456, 463, ((-2) | 0), 2808, 80, 0, 795, 2, 0, 2851, ((-2) | 0), 750, ((-1) | 0), 2, ((-2) | 0), 0, ((-2) | 0), ((-2) | 0), ((-1) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-1) | 0), 16, 15, 8, ((-2) | 0), ((-2) | 0), 2, 4, ((-2) | 0), 1135, ((-2) | 0), ((-2) | 0), ((-2) | 0), 1, ((-2) | 0), 793, 0, 0, ((-2) | 0), 519, 3152, 3152, ((-2) | 0), 0, 10, ((-2) | 0), ((-2) | 0), 57]);

function Solve(x: Int32Array): number {
    let run: number = 0;
    let total: number = 0;
    let scale: number = 1;
    for (let i: number = 0; (i < x[1]); (i = ((i + 1) | 0))) {
        if ((((((((x[0] >> i) | 0)) & 1) | 0)) !== 0)) {
            (run = ((run + 1) | 0));
            if ((run === 4)) {
                return ((-1) | 0);
            }
        }
        else {
            (total = ((total + (Math.imul(scale, (((run + 1) | 0))) | 0)) | 0));
            (scale = (Math.imul(scale, 7) | 0));
            (run = 0);
        }
    }
    return ((run === 0) ? total : ((-2) | 0));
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
