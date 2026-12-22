const Width: number = 10;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 1, 1, 1, 0, 0, 1, 1, 0, 0, 0, 1, 1, 0, 0, 1, 1, 1, 0, 0, 0, 1, 1, 0, 0, 0, 1, 1, 0, 0, 0, 3, 1, 1, 3, 2, 1, 3, 2, 0, 3, 1, 1, 0, 1, 1, 3, 3, 2, 3, 1, 2, 3, 3, 3, 2, 1, 3, 0, 1, 2, 3, 3, 2, 1, 0, 1, 1, 1, 0, 0, 1, 1, 1, 0, 1, 2, 3, 1, 1, 1, 2, 1, 0, 3, 1, 1, 2, 2, 0, 3, 1, 1, 3, 0, 0, 1, 2, 0, 2, 3, 2, 1, 2, 0, 0, 2, 3, 0, 1, 0, 3, 2, 3, 3, 3, 3, 1, 0, 3, 1, 2, 2, 2, 1, 3, 3, 2, 2, 0, 2, 3, 1, 2, 0, 1, 2, 3, 3, 2, 2, 3, 1, 3, 2, 1, 3, 2, 0, 0, 0, 1, 1, 2, 1, 0, 2, 3, 0, 3, 3, 1, 2, 2, 2, 3, 1, 3, 3, 1, 1, 1, 2, 1, 1, 3, 2, 1, 1, 2, 3, 2, 2, 0, 1, 3, 3, 1, 0, 0, 3, 3, 1, 0, 2, 2, 1, 2, 1, 1, 1, 1, 3, 2, 1, 2, 2, 2, 2, 3, 2, 3, 3, 0, 2, 1, 1, 3, 2, 1, 0, 3, 3, 0, 1, 1, 3, 3, 2, 2, 1, 3, 1, 2, 2, 1, 2, 2, 1, 0, 3, 2, 3, 2, 3, 1, 1, 1, 2, 1, 3, 3, 1, 3, 1, 3, 3, 3, 2, 0, 0, 1, 2, 0, 1, 0, 2, 2, 2, 1, 3, 3, 1, 0, 0, 3, 1, 3, 3, 2, 1, 2, 3, 1, 3, 3, 2, 1, 3, 2, 1, 3, 3, 3, 2, 3, 2, 2, 0, 2, 2, 2, 2, 3, 3, 2, 1, 2, 0, 2, 3, 3, 3, 2, 2, 3, 3, 1, 2, 0, 0, 3, 2, 1, 2, 3, 2, 1, 2, 1, 0, 2, 2, 3, 3, 1, 1, 1, 2, 0, 2, 3, 3, 1, 0, 2, 1, 2, 0, 2, 0, 3, 1, 3, 1, 1, 1, 1, 3, 1, 3, 2, 1, 1, 1, 3, 1, 2, 2, 1, 3, 2, 3, 0, 1, 3, 3, 1, 2, 3, 1, 1, 3, 0, 0, 1, 1, 2, 3, 0, 1, 3, 2, 0, 1, 0, 3, 2, 0, 1, 2, 2, 3, 2, 0, 3, 1, 2, 1, 2, 3, 1, 2, 2, 2, 1, 1, 2, 2, 3, 1, 3, 3, 0, 3, 0, 3, 2, 0, 0, 1, 3, 1, 2, 0, 2, 2, 3, 2, 2, 1, 2, 2, 0, 2, 0, 3, 1, 2, 1, 2, 1, 2, 1, 3, 3, 2, 2, 3, 3, 0, 2, 2, 1, 3, 2, 2, 2, 2, 3, 2, 2, 3, 1, 1, 1, 3, 1]);

const Expected: Int32Array = new Int32Array([16, 14, 10, 44, 52, 40, 50, 36, 32, 26, 48, 54, 56, 44, 40, 42, 38, 32, 38, 38, 42, 64, 70, 30, 42, 48, 36, 44, 48, 58, 40, 54, 48, 32, 50, 32, 32, 44, 38, 62, 46, 32, 64, 48, 40, 38, 48, 54]);

function Solve(x: Int32Array): number {
    let a: number = x[3];
    let b: number = x[4];
    let c: number = x[8];
    let d: number = x[9];
    let u: number = (((Math.min(((x[0] + a) | 0), ((x[5] + c) | 0)) | 0) - (Math.max(x[0], x[5]) | 0)) | 0);
    let v: number = (((Math.min(((x[1] + b) | 0), ((x[6] + d) | 0)) | 0) - (Math.max(x[1], x[6]) | 0)) | 0);
    let w: number = ((2 - (Math.abs(((x[2] - x[7]) | 0)) | 0)) | 0);
    let surface: number = (Math.imul(2, ((((((((Math.imul(a, b) | 0) + (Math.imul(2, (((a + b) | 0))) | 0)) | 0) + (Math.imul(c, d) | 0)) | 0) + (Math.imul(2, (((c + d) | 0))) | 0)) | 0))) | 0);
    if ((((u < 0) || (v < 0)) || (w < 0))) {
        return surface;
    }
    return ((surface - (Math.imul(2, ((((((Math.imul(u, v) | 0) + (Math.imul(v, w) | 0)) | 0) + (Math.imul(w, u) | 0)) | 0))) | 0)) | 0);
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
