const Width: number = 7;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 4, 1, 2, 3, 4, 5, 6, 4, 0, 1, 7, 9, 0, 1, 3, 11, 9, 2, 2, 6, 3, 7, 6, 2, 4, 9, 0, 10, 10, 1, 7, 7, 6, 8, 7, 1, 5, 8, 1, 2, 5, 11, 5, 1, 6, 8, 0, 1, 9, 6, 12, 9, 9, 6, 2, 8, 9, 7, 7, 10, 12, 2, 0, 6, 4, 5, 3, 6, 8, 9, 5, 6, 1, 0, 8, 1, 10, 9, 4, 8, 2, 12, 12, 8, 10, 9, 4, 6, 3, 8, 11, 12, 6, 12, 2, 8, 6, 7, 10, 11, 7, 7, 2, 5, 11, 3, 11, 4, 8, 2, 11, 12, 8, 12, 12, 5, 4, 7, 6, 6, 12, 9, 9, 12, 2, 12, 7, 7, 5, 4, 8, 1, 7, 2, 8, 11, 2, 3, 9, 11, 9, 3, 2, 12, 8, 8, 11, 10, 2, 0, 2, 1, 6, 8, 4, 2, 0, 12, 6, 1, 3, 4, 2, 9, 4, 12, 9, 4, 9, 12, 1, 11, 6, 5, 11, 4, 4, 2, 2, 6, 5, 6, 4, 11, 6, 8, 8, 11, 11, 0, 12, 11, 12, 4, 7, 4, 4, 10, 6, 5, 4, 11, 7, 4, 0, 11, 12, 5, 4, 12, 3, 11, 5, 9, 0, 6, 3, 7, 12, 12, 10, 2, 3, 7, 2, 2, 11, 11, 12, 9, 3, 3, 1, 11, 1, 1, 6, 7, 11, 3, 8, 1, 4, 0, 12, 7, 7, 5, 3, 8, 4, 4, 12, 2, 5, 8, 6, 10, 1, 11, 5, 6, 5, 6, 3, 8, 8, 6, 6, 5, 12, 12, 3, 3, 6, 6, 11, 3, 11, 10, 4, 2, 9, 4, 4, 3, 3, 7, 2, 12, 1, 10, 9, 5, 12, 3, 3, 3, 10, 4, 9, 7, 4, 8, 11, 0, 11, 9, 1, 10, 11, 9, 6, 9, 8, 3, 10, 1, 12, 1, 3, 7, 7, 7, 5, 11, 11, 7, 9, 11, 2, 4, 2, 8, 9, 2, 3, 11, 7, 11, 6, 6, 1, 0, 7, 11, 7, 7, 6, 5, 3, 0, 6, 10, 1, 11, 8, 9, 11, 2, 8, 6, 10, 0, 10, 7, 5, 5, 3, 10, 4, 10, 2, 1, 7, 2, 3, 10, 10, 4, 2, 7, 6, 3, 11, 5, 11, 0, 8, 1, 10, 9]);

const Expected: Int32Array = new Int32Array([1, 81, 38, 111, 94, 54, 122, 68, 122, 78, 128, 71, 58, 136, 98, 58, 126, 99, 45, 74, 138, 96, 45, 73, 76, 93, 50, 61, 109, 197, 110, 143, 100, 154, 67, 78, 84, 101, 57, 61, 99, 49, 122, 62, 90, 159, 115, 88, 55, 67, 92, 122, 111, 85, 61, 107, 126]);

function Solve(x: Int32Array): number {
    let pending: number = 0;
    let sum: number = 0;
    let rank: number = 0;
    for (let i: number = 1; (i < 7); (i = ((i + 1) | 0))) {
        (pending = ((pending | ((1 << x[i]) | 0)) | 0));
    }
    for (let floor: number = x[0]; (floor <= 12); (floor = ((floor + 1) | 0))) {
        if (((((pending & (((1 << floor) | 0))) | 0)) !== 0)) {
            (sum = ((sum + (Math.imul(((rank = ((rank + 1) | 0))), (((floor + 1) | 0))) | 0)) | 0));
        }
    }
    for (let floor: number = ((x[0] - 1) | 0); (floor >= 0); (floor = ((floor - 1) | 0))) {
        if (((((pending & (((1 << floor) | 0))) | 0)) !== 0)) {
            (sum = ((sum + (Math.imul(((rank = ((rank + 1) | 0))), (((floor + 1) | 0))) | 0)) | 0));
        }
    }
    return sum;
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
