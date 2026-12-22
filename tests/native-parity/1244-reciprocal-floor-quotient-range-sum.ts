const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 4, 12, 1, 12, 32, 3, 32, 17, 17, 17, 47, 32, 113, 156, 2, 12, 3, 9, 94, 76, 91, 136, 101, 25, 126, 114, 99, 125, 81, 142, 149, 99, 85, 110, 74, 138, 147, 121, 31, 96, 143, 5, 117, 31, 51, 52, 56, 21, 91, 25, 101, 135, 104, 35, 38, 77, 143, 147, 58, 24, 30, 14, 90, 135, 126, 5, 131, 34, 32, 122, 60, 33, 86, 102, 20, 70, 89, 85, 96, 64, 45, 123, 131, 63, 107, 109, 97, 104, 148, 114, 121, 109, 7, 145, 0, 44, 55, 43, 31, 114, 60, 33, 134, 80, 14, 146, 85, 38, 146, 61, 48, 114, 138, 30, 138, 61, 40, 135, 154, 31, 149, 89, 62, 68, 154, 19, 132, 61, 45, 84, 49, 52, 90, 20, 57, 98, 117, 22, 103, 62, 58, 133, 73, 34, 51, 126, 44, 114, 119, 68, 120, 77, 79, 134, 18, 36, 75, 25, 58, 94, 96, 94, 95, 55, 60, 93, 112, 51, 120, 80, 24, 62, 30, 6, 78, 93, 16, 20, 118, 101, 131, 155, 99, 119, 120, 5, 63, 102, 21, 130]);

const Expected: Int32Array = new Int32Array([0, 35, 71, 1, 16, 326, 0, 0, 113, 16, 0, 15, 0, 106, 409, 0, 44, 0, 8, 0, 13, 0, 373, 3, 28, 105, 5, 20, 48, 8, 8, 265, 0, 13, 28, 117, 53, 14, 171, 22, 195, 7, 250, 17, 0, 0, 147, 5, 21, 91, 52, 0, 0, 0, 2, 0, 68, 59, 43, 23, 18, 21, 295, 132]);

function Solve(x: Int32Array): number {
    let total: number = 0;
    for (let i: number = x[1]; (i <= x[2]); ) {
        let q: number = ((x[0] / i) | 0);
        if ((q === 0)) {
            break;
        }
        let end: number = (Math.min(x[2], ((x[0] / q) | 0)) | 0);
        (total = ((total + (Math.imul((((((end - i) | 0) + 1) | 0)), q) | 0)) | 0));
        (i = ((end + 1) | 0));
    }
    return total;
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
