const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 3, 0, 0, 3, 1, 0, 3, 2, 0, 3, 3, 0, 4, 0, 0, 4, 1, 0, 4, 2, 0, 4, 3, 0, 5, 0, 0, 5, 1, 0, 5, 2, 0, 5, 3, 1, 2, 0, 1, 2, 1, 1, 2, 2, 1, 2, 3, 1, 3, 0, 1, 3, 1, 1, 3, 2, 1, 3, 3, 1, 4, 0, 1, 4, 1, 1, 4, 2, 1, 4, 3, 1, 5, 0, 1, 5, 1, 1, 5, 2, 1, 5, 3, 2, 1, 0, 2, 1, 1, 2, 1, 2, 2, 1, 3, 2, 2, 0, 2, 2, 1, 2, 2, 2, 2, 2, 3, 2, 3, 0, 2, 3, 1, 2, 3, 2, 2, 3, 3, 2, 4, 0, 2, 4, 1, 2, 4, 2, 2, 4, 3, 2, 5, 0, 2, 5, 1, 2, 5, 2, 2, 5, 3, 3, 0, 0, 3, 0, 1, 3, 0, 2, 3, 0, 3, 3, 1, 0, 3, 1, 1, 3, 1, 2, 3, 1, 3, 3, 2, 0, 3, 2, 1, 3, 2, 2, 3, 2, 3, 3, 3, 0, 3, 3, 1, 3, 3, 2, 3, 3, 3, 3, 4, 0, 3, 4, 1, 3, 4, 2, 3, 4, 3, 3, 5, 0, 3, 5, 1, 3, 5, 2, 3, 5, 3, 4, 0, 0, 4, 0, 1, 4, 0, 2, 4, 0, 3, 4, 1, 0, 4, 1, 1, 4, 1, 2, 4, 1, 3, 4, 2, 0, 4, 2, 1, 4, 2, 2, 4, 2, 3, 4, 3, 0, 4, 3, 1, 4, 3, 2, 4, 3, 3, 4, 4, 0, 4, 4, 1, 4, 4, 2, 4, 4, 3, 4, 5, 0, 4, 5, 1, 4, 5, 2, 4, 5, 3, 5, 0, 0, 5, 0, 1, 5, 0, 2, 5, 0, 3, 5, 1, 0, 5, 1, 1, 5, 1, 2, 5, 1, 3, 5, 2, 0, 5, 2, 1, 5, 2, 2, 5, 2, 3, 5, 3, 0, 5, 3, 1, 5, 3, 2, 5, 3, 3, 5, 4, 0, 5, 4, 1, 5, 4, 2, 5, 4, 3, 5, 5, 0, 5, 5, 1, 5, 5, 2, 5, 5, 3]);

const Expected: Int32Array = new Int32Array([1, 0, 0, 0, 4, 0, 0, 0, 10, 0, 0, 0, 1, 1, 0, 0, 4, 3, 0, 0, 10, 6, 0, 0, 20, 10, 0, 0, 1, 1, 1, 0, 4, 4, 2, 0, 10, 9, 3, 0, 20, 16, 4, 0, 35, 25, 5, 0, 1, 1, 1, 1, 4, 4, 4, 1, 10, 10, 7, 1, 20, 19, 10, 1, 35, 31, 13, 1, 56, 46, 16, 1, 4, 4, 4, 4, 10, 10, 10, 4, 20, 20, 16, 4, 35, 34, 22, 4, 56, 52, 28, 4, 84, 74, 34, 4, 10, 10, 10, 10, 20, 20, 20, 10, 35, 35, 30, 10, 56, 55, 40, 10, 84, 80, 50, 10, 120, 110, 60, 10]);

function Choose(n: number, k: number): number {
    if ((k > n)) {
        return 0;
    }
    let total: number = 1;
    for (let i: number = 1; (i <= k); (i = ((i + 1) | 0))) {
        (total = (((Math.imul(total, (((((n - i) | 0) + 1) | 0))) | 0) / i) | 0));
    }
    return total;
}

function Solve(x: Int32Array): number {
    let count: number = 0;
    for (let n: number = x[2]; (n <= 3); (n = ((n + 1) | 0))) {
        (count = ((count + (Math.imul(Choose(x[0], n), Choose(x[1], ((3 - n) | 0))) | 0)) | 0));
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
