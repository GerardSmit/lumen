const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 2, 3, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 5, 1, 4, ((-3) | 0), 1, 1, 1, ((-1) | 0), 4, 4, 9, ((-5) | 0), 2, 8, 5, 3, 4, 7, 12, 5, 4, 5, 6, ((-5) | 0), 1, 7, 9, ((-3) | 0), 2, 5, 4, ((-1) | 0), 5, 3, 11, 2, 4, 3, 11, 2, 3, 2, 12, ((-4) | 0), 2, 4, 7, 0, 1, 7, 11, 2, 1, 6, 2, ((-3) | 0), 4, 1, 6, 2, 1, 3, 8, 4, 1, 3, 12, ((-2) | 0), 2, 7, 11, ((-2) | 0), 3, 2, 5, 4, 5, 4, 6, 3, 4, 4, 9, 3, 2, 7, 8, ((-2) | 0), 5, 3, 7, 1, 1, 6, 4, ((-3) | 0), 4, 4, 10, 0, 1, 8, 4, ((-4) | 0), 5, 5, 6, ((-2) | 0), 3, 4, 1, 0, 3, 8, 8, 3, 2, 7, 10, ((-2) | 0), 5, 8, 8, 2, 3, 6, 8, ((-1) | 0), 4, 8, 3, ((-3) | 0), 1, 1, 4, 1, 3, 8, 11, 3, 3, 2, 11, 2, 3, 7, 1, 4, 3, 2, 8, 3, 1, 7, 1, ((-1) | 0), 1, 4, 5, 2, 3, 1, 7, ((-1) | 0), 2, 2, 5, ((-3) | 0), 5, 4, 7, 3, 4, 4, 3, 5, 2, 5, 2, 3, 1, 7, 8, ((-5) | 0), 1, 5, 4, ((-1) | 0), 5, 2, 6, ((-3) | 0), 2, 5, 4, 5, 5, 4, 9, 2, 2, 5, 4, ((-1) | 0), 2, 5, 3, ((-1) | 0), 3, 5, 3, 1, 3, 2, 7, 5, 5, 8, 12, 5, 2, 5, 3, ((-4) | 0), 3, 6, 9, ((-5) | 0), 1, 4, 1, 3, 2, 4, 10, 2, 4, 2, 7, ((-3) | 0), 1, 7, 3, ((-5) | 0), 1, 7, 6]);

const Expected: Int32Array = new Int32Array([0, 1, 0, 2, 2, 1, 2, 2, 2, 2, 2, 1, 1, 1, 2, 0, 2, 1, 0, 1, 2, 1, 2, 2, 2, 2, 1, 2, 0, 2, 2, 0, 2, 2, 2, 2, 0, 1, 1, 2, 2, 2, 0, 0, 0, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 0, 2, 2, 2, 2, 1, 1, 2, 2]);

function Solve(x: Int32Array): number {
    let flow: number = (Math.imul((Math.imul((Math.imul(2, (Math.abs(x[0]) | 0)) | 0), x[1]) | 0), x[2]) | 0);
    let v: number = x[3];
    return ((flow < (Math.imul(2, v) | 0)) ? 0 : ((flow < (Math.imul(5, v) | 0)) ? 1 : 2));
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
