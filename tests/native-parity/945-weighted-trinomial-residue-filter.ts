const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 1, 1, 1, 4, 1, 0, 1, 4, 2, 3, 4, 6, 2, 0, 3, 1, 4, 1, 4, 1, 1, 4, 1, 6, 0, 2, 0, 2, 3, 0, 0, 6, 0, 2, 4, 0, 4, 4, 3, 6, 4, 3, 3, 0, 0, 0, 2, 0, 1, 1, 1, 1, 2, 2, 0, 5, 0, 0, 4, 2, 1, 3, 2, 1, 4, 1, 2, 0, 0, 2, 3, 5, 4, 0, 0, 2, 4, 0, 3, 1, 4, 1, 0, 5, 0, 2, 2, 6, 3, 3, 2, 5, 4, 3, 3, 1, 2, 2, 2, 4, 3, 0, 3, 4, 4, 4, 2, 5, 4, 3, 4, 1, 0, 1, 3, 3, 0, 4, 0, 0, 4, 0, 0, 4, 1, 1, 3, 5, 4, 1, 3, 6, 2, 2, 0, 2, 4, 2, 3, 2, 2, 4, 0, 4, 3, 3, 0, 6, 1, 3, 2, 6, 0, 0, 2, 3, 2, 0, 4, 0, 2, 2, 3, 2, 4, 2, 4, 4, 4, 2, 0, 0, 1, 4, 3, 0, 1, 1, 3, 0, 0, 1, 3, 2, 4, 0, 1, 3, 1, 2, 1, 6, 1, 1, 3, 2, 2, 0, 0, 6, 4, 4, 3, 1, 3, 3, 2, 1, 1, 2, 3, 6, 2, 0, 4, 2, 2, 0, 0, 0, 3, 1, 4, 0, 3, 3, 3, 3, 1, 4, 3, 3, 2, 4, 2, 1]);

const Expected: Int32Array = new Int32Array([1, 27, 5, 177129, 2, 4, 16038, 0, 729, 1, 590521, 1, 1, 1, 352, 0, 1, 1, 1050, 16, 4, 1184, 1408, 10923, 4, 432, 405, 33344, 4, 28, 1, 256, 1031, 87286, 4, 28, 528, 16038, 15534, 8, 1, 16, 3328, 1, 1, 1, 6, 65, 1366, 7, 64, 4, 3, 15534, 4, 1, 1, 243, 164, 2]);

function Solve(x: Int32Array): number {
    let a: number = 1;
    let b: number = 0;
    let c: number = 0;
    for (let n: number = 0; (n < x[3]); (n = ((n + 1) | 0))) {
        let u: number = (((((Math.imul(a, x[0]) | 0) + (Math.imul(c, x[1]) | 0)) | 0) + (Math.imul(b, x[2]) | 0)) | 0);
        let v: number = (((((Math.imul(b, x[0]) | 0) + (Math.imul(a, x[1]) | 0)) | 0) + (Math.imul(c, x[2]) | 0)) | 0);
        let w: number = (((((Math.imul(c, x[0]) | 0) + (Math.imul(b, x[1]) | 0)) | 0) + (Math.imul(a, x[2]) | 0)) | 0);
        (a = u);
        (b = v);
        (c = w);
    }
    return a;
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
