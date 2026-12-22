const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 100, 100, 100, 30, 40, 50, 100, 10, 0, 0, 90, 90, 20, 20, 20, 23, 38, 20, 33, 32, 38, 36, 9, 29, 40, 44, 19, 37, 42, 82, 50, 96, 49, 97, 28, 29, 93, 96, 46, 3, 78, 46, 30, 74, 8, 68, 34, 73, 57, 11, 12, 25, 55, 7, 42, 32, 32, 23, 66, 30, 98, 82, 84, 9, 99, 92, 14, 70, 14, 65, 72, 96, 7, 44, 84, 79, 86, 3, 82, 2, 68, 84, 23, 90, 30, 50, 5, 88, 4, 15, 4, 70, 45, 16, 45, 67, 40, 38, 86, 68, 41, 92, 78, 16, 40, 82, 28, 59, 94, 94, 9, 71, 74, 69, 36, 96, 74, 90, 52, 21, 87, 3, 72, 69, 71, 93, 98, 19, 89, 100, 51, 90, 18, 6, 85, 91, 10, 47, 0, 57, 78, 16, 49, 35, 3, 95, 75, 90, 33, 38, 21, 54, 59, 82, 85, 28, 88, 62, 77, 3, 20, 100, 8, 63, 91, 9, 9, 76, 53, 65, 42, 79, 2, 68, 24, 84, 74, 84, 14, 32, 19, 44, 26, 77, 73, 6, 51, 14, 2, 49, 4, 100, 100, 46, 30]);

const Expected: Int32Array = new Int32Array([0, 40, 10, 40, 0, 8, 14, 11, 5, 24, 9, 26, 38, 38, 1, 31, 19, 21, 28, 16, 15, 39, 3, 17, 23, 1, 39, 4, 22, 32, 26, 2, 4, 9, 19, 23, 27, 39, 28, 16, 38, 8, 25, 36, 40, 0, 27, 0, 8, 1, 35, 7, 37, 34, 0, 2, 0, 25, 3, 10, 27, 11, 39, 35, 1, 40]);

function Solve(x: Int32Array): number {
    let likelihood: number = (Math.imul(x[0], x[1]) | 0);
    let weight: number = ((likelihood + (Math.imul((((100 - x[0]) | 0)), x[2]) | 0)) | 0);
    return ((weight === 0) ? 0 : (((Math.imul(40, likelihood) | 0) / weight) | 0));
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
