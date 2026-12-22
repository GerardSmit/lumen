const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 1, 0, 3, 3, 3, ((-3) | 0), 3, ((-8) | 0), 3, 8, 3, 8, 0, ((-10) | 0), 2, 1, 6, 4, 9, 11, 6, ((-10) | 0), 9, ((-9) | 0), 2, ((-3) | 0), 8, 6, 7, ((-10) | 0), 2, 2, 3, ((-3) | 0), 3, 11, 6, 9, 2, ((-6) | 0), 7, 10, 8, 1, 0, ((-1) | 0), 5, ((-4) | 0), 2, ((-8) | 0), 1, ((-6) | 0), 1, ((-1) | 0), 8, ((-2) | 0), 3, ((-11) | 0), 3, ((-9) | 0), 7, 7, 6, 8, 0, 7, 8, 8, 4, 4, 3, 5, 0, ((-7) | 0), 1, 7, 0, ((-11) | 0), 5, ((-7) | 0), 3, ((-10) | 0), 0, 6, 1, 11, 2, ((-6) | 0), 6, 9, 9, ((-4) | 0), 7, 7, 8, 6, 3, 7, 8, ((-3) | 0), 5, ((-6) | 0), 4, ((-6) | 0), 8, ((-7) | 0), 0, ((-7) | 0), 8, 6, 4, 10, 8, 1, 8, ((-2) | 0), 1, ((-4) | 0), 9, ((-9) | 0), 7, 1, 0, 4, 3, 9, 4, ((-6) | 0), 0, 0, 5, ((-4) | 0), 6, ((-4) | 0), 3, 5]);

const Expected: Int32Array = new Int32Array([0, 2, 0, 108, 108, 0, 0, 0, 5, 64, 0, 864, 2916, 32, 88, 1372, 0, 108, 0, 0, 32, 0, 833, 0, 486, 32, 4, 4, 1400, 108, 108, 0, 0, 0, 0, 0, 0, 0, 0, 0, 500, 108, 0, 0, 32, 0, 2366, 0, 88, 0, 1573, 500, 256, 2025, 0, 88, 0, 833, 1400, 4, 2916, 540, 0, 0, 256, 0, 486, 800, 0]);

function Solve(x: Int32Array): number {
    let r: number = x[0];
    let h: number = (Math.max(0, (Math.min((Math.imul(2, r) | 0), ((r - x[1]) | 0)) | 0)) | 0);
    return (Math.imul((Math.imul(h, h) | 0), ((((Math.imul(3, r) | 0) - h) | 0))) | 0);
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
