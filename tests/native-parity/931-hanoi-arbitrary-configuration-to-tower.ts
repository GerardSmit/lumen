const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 1, 2, 1, 0, 1, 2, 0, 2, 2, 2, 2, 2, 0, 2, 0, 0, 0, 1, 2, 0, 0, 2, 1, 1, 2, 2, 0, 1, 1, 2, 0, 0, 0, 0, 1, 2, 2, 2, 1, 1, 0, 1, 2, 1, 1, 0, 0, 1, 1, 0, 1, 2, 0, 1, 1, 0, 0, 0, 1, 1, 0, 2, 0, 1, 1, 2, 2, 0, 0, 1, 1, 1, 0, 2, 2, 1, 2, 2, 2, 0, 0, 2, 2, 2, 1, 1, 2, 2, 1, 0, 1, 0, 0, 2, 2, 0, 2, 2, 1, 2, 2, 2, 0, 0, 0, 2, 0, 0, 0, 2, 2, 1, 1, 0, 1, 1, 2, 0, 2, 2, 2, 1, 1, 1, 2, 0, 0, 0, 2, 1, 1, 1, 1, 2, 1, 2, 0, 0, 1, 0, 1, 0, 2, 0, 1, 2, 2, 1, 2, 2, 0, 2, 2, 0, 0, 2, 0, 1, 1, 0, 2, 1, 2, 2, 2, 0, 0, 2, 0, 2, 1, 1, 1, 2, 2, 1, 2, 1, 1, 1, 1, 1, 1, 0, 2, 1, 0, 2, 2, 2, 2, 0, 1, 1, 1, 0, 0, 0, 2, 0, 0, 1, 0, 0, 1, 1, 1, 0, 2, 0, 2, 2, 0, 1, 2, 0, 2, 2, 0, 1, 1, 1, 2, 2, 2, 1, 2, 2, 1, 0, 2, 1, 2, 1, 2, 0, 0, 0, 2, 0, 2, 2, 2, 1, 2, 0, 0, 1, 1, 2, 0, 2, 0, 1, 1, 1, 2, 1, 1, 2, 2, 2, 0, 2, 1, 0, 2, 1, 1, 0, 2, 1, 1, 0, 2, 2, 1, 0, 2, 2, 0, 0, 1, 2, 1, 2, 1, 0, 2, 1, 1, 0, 2, 1, 2, 2, 0, 2, 0, 1, 0, 2, 0, 1, 1, 0, 2, 1, 1, 2, 2, 0, 2, 1, 2, 2, 1, 0, 0, 0, 1, 0, 2, 2, 2, 2, 1, 0, 0, 2, 1, 2, 1, 2, 0, 1, 0, 1, 0, 0, 1, 2, 0, 0, 2, 1]);

const Expected: Int32Array = new Int32Array([0, 31, 22, 7, 12, 26, 19, 2, 15, 29, 22, 6, 20, 30, 31, 24, 12, 29, 29, 31, 31, 19, 7, 17, 24, 27, 26, 27, 27, 29, 11, 25, 31, 5, 31, 28, 31, 19, 19, 31, 20, 5, 29, 30, 5, 6, 21, 31, 11, 27, 31, 29, 21, 26, 14, 30, 16, 26, 13, 18]);

function Solve(x: Int32Array): number {
    let total: number = 0;
    let target: number = x[5];
    for (let k: number = 4; (k >= 0); (k = ((k - 1) | 0))) {
        let fromPeg: number = x[k];
        if ((fromPeg === target)) {
            continue;
        }
        (total = ((total + ((1 << k) | 0)) | 0));
        (target = ((((3 - fromPeg) | 0) - target) | 0));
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
