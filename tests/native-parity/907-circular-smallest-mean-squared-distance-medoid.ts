const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 11, 0, 11, 0, 11, 0, 0, 6, 0, 6, 0, 6, 11, 3, 7, 5, 10, 10, 6, 9, 5, 6, 0, 4, 1, 4, 11, 7, 5, 6, 5, 6, 9, 9, 5, 10, 11, 3, 3, 10, 7, 9, 5, 11, 5, 11, 0, 8, 9, 6, 8, 3, 2, 11, 0, 4, 3, 3, 3, 3, 10, 1, 10, 8, 7, 2, 9, 0, 10, 7, 11, 0, 2, 11, 2, 0, 8, 4, 5, 8, 0, 3, 1, 3, 4, 2, 1, 9, 0, 8, 9, 5, 2, 6, 4, 9, 11, 3, 6, 9, 1, 6, 0, 11, 10, 6, 6, 6, 8, 10, 3, 7, 8, 7, 4, 3, 6, 11, 0, 11, 0, 3, 6, 1, 6, 10, 6, 3, 6, 0, 5, 5, 3, 8, 6, 1, 4, 2, 3, 5, 9, 6, 3, 8, 8, 6, 5, 10, 7, 3, 1, 3, 5, 5, 7, 0, 8, 1, 3, 3, 2, 3, 3, 2, 8, 9, 10, 11, 4, 2, 1, 8, 7, 5, 3, 3, 3, 10, 6, 5, 3, 6, 8, 2, 7, 4, 10, 8, 6, 8, 11, 6, 5, 0, 2, 6, 3, 8, 9, 7, 5, 7, 8, 0, 11, 7, 6, 3, 1, 1, 9, 2, 11, 8, 1, 10, 4, 10, 3, 3, 5, 2, 7, 10, 11, 5, 11, 10, 11, 9, 11, 7, 4, 8, 6, 10, 4, 0, 7, 0, 3, 8, 9, 10, 8, 11, 2, 11, 7, 6, 9, 2, 8, 0, 11, 8, 4, 3, 7, 2, 2, 1, 1, 8, 3, 6, 8, 4, 3, 4, 3, 10, 1, 8, 3, 9, 9, 10, 9, 9, 5, 7, 11, 3, 1, 4, 1, 8, 0, 1, 3, 5, 3, 9, 2, 6, 7, 5, 7, 2, 8, 1, 9, 11, 11, 10, 11, 8, 7, 7, 1, 1, 3, 8, 4, 1, 1, 9, 8, 11, 4, 2, 6, 2, 4, 4, 10, 5, 8, 11, 3, 4, 3, 4, 3, 5, 10, 9, 7, 3, 7, 3]);

const Expected: Int32Array = new Int32Array([0, 0, 3, 8, 5, 4, 7, 11, 9, 6, 3, 10, 10, 0, 3, 0, 6, 2, 8, 7, 2, 2, 4, 4, 6, 6, 3, 3, 11, 4, 3, 5, 8, 4, 8, 3, 11, 2, 9, 8, 8, 10, 10, 0, 0, 5, 0, 8, 1, 1, 5, 10, 10, 0, 3, 7, 4, 6]);

function Solve(x: Int32Array): number {
    let best: number = 1024;
    let phase: number = 0;
    for (let p: number = 0; (p < 12); (p = ((p + 1) | 0))) {
        let loss: number = 0;
        for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
            let d: number = (Math.abs(((p - x[i]) | 0)) | 0);
            (d = (Math.min(d, ((12 - d) | 0)) | 0));
            (loss = ((loss + (Math.imul(d, d) | 0)) | 0));
        }
        if ((loss < best)) {
            (best = loss);
            (phase = p);
        }
    }
    return phase;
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
