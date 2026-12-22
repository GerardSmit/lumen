const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 17, 2, 4, 3, 5, 6, 9, 7, 11, 7, 12, 14, 12, 18, 5, 20, 5, 14, 24, 4, 1, 4, 13, 25, 15, 18, 25, 2, 2, 5, 22, 9, 21, 1, 3, 18, 17, 8, 25, 1, 13, 23, 18, 2, 21, 16, 2, 4, 23, 3, 6, 7, 22, 3, 8, 14, 17, 9, 5, 13, 21, 14, 24, 11, 7, 19, 11, 16, 21, 16, 3, 1, 19, 5, 24, 16, 22, 19, 8, 10, 8, 23, 12, 11, 3, 24, 23, 12, 9, 5, 20, 19, 15, 2, 4, 19, 16, 7, 25, 2, 23, 23, 19, 11, 25, 2, 13, 13, 7, 12, 11, 14, 22, 13, 5, 9, 19, 16, 3, 20, 5, 16, 18, 3, 15, 19, 8, 25, 10, 19, 13]);

const Expected: Int32Array = new Int32Array([((-1) | 0), ((-1) | 0), ((-2) | 0), 7, ((-2) | 0), 59, 65, ((-2) | 0), 67, ((-2) | 0), ((-2) | 0), ((-1) | 0), 35, ((-2) | 0), 407, ((-2) | 0), 83, ((-2) | 0), ((-1) | 0), 271, 167, ((-1) | 0), 373, 19, ((-2) | 0), 65, ((-2) | 0), 125, 13, 207, 31, 239, ((-2) | 0), 59, 179, 299, 29, ((-1) | 0), 91, ((-2) | 0), 125, ((-2) | 0), 241, 19, 505, ((-2) | 0), ((-2) | 0), 251, ((-2) | 0), 269, 143, 21, 395, 239, 11, 71, 109, ((-2) | 0), 47, 143, 29, ((-2) | 0), ((-2) | 0), ((-2) | 0), 125, ((-2) | 0), 215]);

function Solve(x: Int32Array): number {
    let a: number = x[0];
    let b: number = x[1];
    let u: number = a;
    let v: number = b;
    while ((v !== 0)) {
        let r: number = ((u % v) | 0);
        (u = v);
        (v = r);
    }
    if ((u > 1)) {
        return ((-2) | 0);
    }
    return (((((Math.imul(a, b) | 0) - a) | 0) - b) | 0);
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
