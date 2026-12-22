const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 4, 6, 8, 0, 4, 6, 8, 1, 4, 6, 8, 24, 4, 6, 8, 208, 8, 6, 9, 31, 11, 1, 6, 56, 5, 10, 3, 73, 3, 3, 6, 22, 3, 1, 6, 32, 1, 12, 5, 10, 10, 10, 1, 53, 3, 7, 12, 57, 8, 6, 4, 52, 7, 1, 5, 21, 12, 1, 3, 80, 8, 7, 6, 15, 1, 4, 10, 10, 4, 2, 8, 75, 1, 4, 11, 21, 6, 12, 4, 50, 12, 3, 2, 23, 1, 2, 6, 19, 5, 9, 10, 44, 2, 1, 12, 55, 9, 2, 1, 3, 6, 8, 2, 10, 10, 11, 9, 49, 5, 8, 8, 8, 1, 7, 6, 0, 4, 6, 1, 33, 8, 5, 10, 57, 11, 7, 6, 28, 7, 2, 7, 24, 2, 3, 1, 44, 4, 8, 8, 61, 3, 2, 3, 43, 9, 12, 2, 25, 3, 12, 7, 20, 7, 9, 2, 62, 10, 7, 2, 48, 2, 6, 7, 58, 4, 6, 4, 51, 4, 6, 9, 1, 3, 4, 3, 64, 12, 12, 10, 68, 1, 11, 4, 52, 9, 6, 2, 13, 3, 9, 4, 65, 4, 7, 10, 44, 1, 4, 11, 68, 5, 12, 2, 39, 5, 3, 6, 68, 10, 3, 4, 26, 4, 8, 5, 63, 3, 12, 12, 33, 10, 11, 1, 18, 6, 2, 7, 70, 11, 5, 4, 80, 2, 9, 6, 4, 9, 2, 10, 28]);

const Expected: Int32Array = new Int32Array([1, 123, 1, 14, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 1, 0, 6, 2, 0, 1, 2, 0, 0, 0, 0, 1, 4, 3, 9, 70, 0, 0, 6, 6, 0, 0, 0, 1, 6, 0, 4, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 4, 4, 1, 5, 5, 4]);

function Solve(x: Int32Array): number {
    let a: number = x[0];
    let b: number = x[1];
    let c: number = x[2];
    let count: number = 0;
    let target: number = x[3];
    if ((target === 0)) {
        return (((Math.imul((Math.imul((((a + 1) | 0)), (((b + 1) | 0))) | 0), (((c + 1) | 0))) | 0) - (Math.imul((Math.imul(a, b) | 0), c) | 0)) | 0);
    }
    for (let i: number = 1; (i <= a); (i = ((i + 1) | 0))) {
        if ((((target % i) | 0) !== 0)) {
            continue;
        }
        let k: number = ((target / i) | 0);
        for (let j: number = 1; (j <= b); (j = ((j + 1) | 0))) {
            if (((((k % j) | 0) === 0) && (((k / j) | 0) <= c))) {
                (count = ((count + 1) | 0));
            }
        }
    }
    return count;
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
