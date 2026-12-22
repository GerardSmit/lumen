const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 4, 4, 8, 4, 4, 9, 4, 4, 0, 6, 3, ((-4) | 0), 1, 4, ((-9) | 0), 0, 1, 6, 7, 7, 3, 4, 6, ((-7) | 0), 4, 7, ((-1) | 0), 8, 8, 9, 8, 5, ((-1) | 0), 6, 3, ((-9) | 0), 2, 7, 6, 2, 6, 9, 6, 0, 2, 4, 7, 5, 6, 0, 2, 1, 6, 7, 3, 2, 7, 0, 2, ((-4) | 0), 8, 8, 5, 0, 1, ((-5) | 0), 0, 2, ((-7) | 0), 1, 5, ((-6) | 0), 7, 1, 1, 1, 4, 0, 5, 4, 5, 3, 1, ((-7) | 0), 3, 2, ((-6) | 0), 6, 6, ((-6) | 0), 8, 8, 3, 6, 8, 8, 7, 7, 3, 4, 4, ((-7) | 0), 8, 3, 9, 6, 1, 6, 6, 8, 2, 3, 7, 2, 0, 2, ((-9) | 0), 4, 6, 9, 3, 8, 0, 6, 4, ((-1) | 0), 7, 3, 6, 7, 4, ((-4) | 0), 7, 0, 8, 3, 7, 4, 6, 4, ((-1) | 0), 3, 6, 1, 3, 1, 8, 7, 4, ((-3) | 0), 4, 7, ((-6) | 0), 0, 2, 7, 5, 6, 2, 7, 8, 9, 0, 6, ((-5) | 0), 1, 4, ((-6) | 0), 0, 7, ((-1) | 0), 1, 3, 4, 8, 0, 0, 5, 0, 5, 8, 6, ((-2) | 0), 0, 8, ((-4) | 0), 6, 1, ((-5) | 0), 7, 6, 0, 6, 3, 9, 1, 4, ((-7) | 0)]);

const Expected: Int32Array = new Int32Array([1, 1, 0, 49, 24, 0, 0, 108, 14, 49, 64, 81, 1, 10, 0, 1, 37, 1, 1, 0, 0, 120, 0, 0, 1, 5, 5, 21, 0, 0, 45, 150, 47, 108, 2, 7, 2, 113, 29, 0, 2, 29, 49, 19, 44, 0, 29, 49, 29, 0, 49, 28, 0, 72, 47, 1, 0, 1, 1, 1, 1, 113, 1, 5, 113, 1, 0]);

function Solve(x: Int32Array): number {
    let a: number = x[0];
    let b: number = x[1];
    let d: number = x[2];
    let sum: number = 0;
    let H: number = (Math.min(a, b) | 0);
    let right: number = a;
    let left: number = b;
    for (let y: number = 0; (y <= H); (y = ((y + 1) | 0))) {
        while (((((Math.imul(right, right) | 0) + (Math.imul(y, y) | 0)) | 0) > (Math.imul(a, a) | 0))) {
            (right = ((right - 1) | 0));
        }
        while (((((Math.imul(left, left) | 0) + (Math.imul(y, y) | 0)) | 0) > (Math.imul(b, b) | 0))) {
            (left = ((left - 1) | 0));
        }
        let width: number = (Math.max(0, (((((Math.min(right, ((d + left) | 0)) | 0) - (Math.max(((-right) | 0), ((d - left) | 0)) | 0)) | 0) + 1) | 0)) | 0);
        (sum = ((sum + (Math.imul((((y === 0) ? 1 : 2)), width) | 0)) | 0));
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
