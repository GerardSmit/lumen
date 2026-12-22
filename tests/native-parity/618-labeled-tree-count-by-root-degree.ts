const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([2, 1, 3, 1, 3, 2, 4, 1, 4, 2, 4, 3, 5, 1, 5, 2, 5, 3, 5, 4, 6, 1, 6, 2, 6, 3, 6, 4, 6, 5, 7, 1, 7, 2, 7, 3, 7, 4, 7, 5, 7, 6]);

const Expected: Int32Array = new Int32Array([1, 2, 1, 9, 6, 1, 64, 48, 12, 1, 625, 500, 150, 20, 1, 7776, 6480, 2160, 360, 30, 1]);

function Solve(x: Int32Array): number {
    let n: number = ((x[0] - 2) | 0);
    let k: number = ((x[1] - 1) | 0);
    let choice: number = 1;
    let power: number = 1;
    for (let i: number = 1; (i <= k); (i = ((i + 1) | 0))) {
        (choice = (((Math.imul(choice, (((((n - i) | 0) + 1) | 0))) | 0) / i) | 0));
    }
    for (let i: number = k; (i < n); (i = ((i + 1) | 0))) {
        (power = (Math.imul(power, ((x[0] - 1) | 0)) | 0));
    }
    return (Math.imul(choice, power) | 0);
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
