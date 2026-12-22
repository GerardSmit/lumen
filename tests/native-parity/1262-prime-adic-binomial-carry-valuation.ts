const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([54, 0, 3, 54, 1, 3, 54, 2, 3, 54, 3, 3, 54, 4, 3, 54, 5, 3, 54, 6, 3, 54, 7, 3, 54, 8, 3, 54, 9, 3, 54, 10, 3, 54, 11, 3, 54, 12, 3, 54, 13, 3, 54, 14, 3, 54, 15, 3, 54, 16, 3, 54, 17, 3, 54, 18, 3, 54, 19, 3, 54, 20, 3, 54, 21, 3, 54, 22, 3, 54, 23, 3, 54, 24, 3, 54, 25, 3, 54, 26, 3, 54, 27, 3, 54, 28, 3, 54, 29, 3, 54, 30, 3, 54, 31, 3, 54, 32, 3, 54, 33, 3, 54, 34, 3, 54, 35, 3, 54, 36, 3, 54, 37, 3, 54, 38, 3, 54, 39, 3, 54, 40, 3, 54, 41, 3, 54, 42, 3, 54, 43, 3, 54, 44, 3, 54, 45, 3, 54, 46, 3, 54, 47, 3, 54, 48, 3, 54, 49, 3, 54, 50, 3, 54, 51, 3, 54, 52, 3, 54, 53, 3, 54, 54, 3, 125, 118, 3, 87, 31, 11, 10, 8, 11, 103, 103, 11, 47, 37, 5, 105, 66, 11, 47, 27, 3, 144, 17, 11, 63, 56, 5, 135, 22, 11, 139, 5, 5, 24, 19, 3, 38, 15, 7, 66, 55, 5, 58, 44, 7, 48, 13, 3, 64, 4, 3, 103, 10, 3, 114, 48, 3, 8, 2, 7, 35, 5, 7, 136, 107, 5, 126, 60, 11, 112, 79, 5, 42, 17, 7, 86, 84, 11, 101, 15, 3, 141, 94, 7, 12, 6, 3, 8, 7, 3, 0, 0, 5, 26, 20, 11, 44, 30, 7, 127, 62, 5, 2, 0, 11, 6, 1, 7, 60, 45, 3, 49, 2, 7, 69, 65, 5, 39, 21, 3, 15, 7, 5, 55, 10, 7, 88, 71, 7, 134, 110, 7, 1, 0, 3, 149, 141, 3, 141, 123, 7, 39, 15, 5, 149, 84, 7, 85, 1, 3, 78, 28, 5, 28, 25, 7]);

const Expected: Int32Array = new Int32Array([0, 3, 3, 2, 3, 3, 2, 3, 3, 1, 3, 3, 2, 3, 3, 2, 3, 3, 1, 3, 3, 2, 3, 3, 2, 3, 3, 0, 3, 3, 2, 3, 3, 2, 3, 3, 1, 3, 3, 2, 3, 3, 2, 3, 3, 1, 3, 3, 2, 3, 3, 2, 3, 3, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 1, 0, 0, 1, 2, 1, 0, 2, 1, 1, 2, 1, 1, 1, 0, 1, 2, 1, 0, 0, 1, 0, 2, 0, 0, 1, 2, 0, 1, 1, 1, 0, 1, 0, 1, 1, 1, 1, 0, 0, 1]);

function Solve(x: Int32Array): number {
    let top: number = x[0];
    let left: number = x[1];
    let right: number = ((top - left) | 0);
    let p: number = x[2];
    let result: number = 0;
    let carry: number = 0;
    while (((left !== 0) || (right !== 0))) {
        (carry = (((((((((left % p) | 0) + ((right % p) | 0)) | 0) + carry) | 0)) / p) | 0));
        (result = ((result + carry) | 0));
        (left = ((left / p) | 0));
        (right = ((right / p) | 0));
    }
    return result;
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
