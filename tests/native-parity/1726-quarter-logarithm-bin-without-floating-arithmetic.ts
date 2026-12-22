const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 2, 3, 4, 5, 7, 8, 16, 32, 63, 64, 127, 82, 107, 64, 47, 103, 17, 109, 120, 11, 58, 22, 1, 52, 33, 41, 106, 96, 95, 34, 103, 73, 18, 103, 6, 91, 127, 27, 125, 38, 66, 72, 6, 22, 30, 103, 46, 18, 120, 26, 36, 44, 68, 91, 109, 101, 73, 12, 42, 18, 21, 76, 53, 39, 44, 26, 118, 127, 117, 24, 84, 4]);

const Expected: Int32Array = new Int32Array([((-1) | 0), 0, 4, 6, 8, 9, 11, 12, 16, 20, 23, 24, 27, 25, 26, 24, 22, 26, 16, 27, 27, 13, 23, 17, 0, 22, 20, 21, 26, 26, 26, 20, 26, 24, 16, 26, 10, 26, 27, 19, 27, 20, 24, 24, 10, 17, 19, 26, 22, 16, 27, 18, 20, 21, 24, 26, 27, 26, 24, 14, 21, 16, 17, 24, 22, 21, 21, 18, 27, 27, 27, 18, 25, 8]);

function Solve(x: Int32Array): number {
    let v: number = (Math.imul(x[0], x[0]) | 0);
    let bin: number = ((-1) | 0);
    for (let k: number = (Math.imul(v, v) | 0); (k !== 0); (k = ((k / 2) | 0))) {
        (bin = ((bin + 1) | 0));
    }
    return bin;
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
