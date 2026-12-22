const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 2, 4, 21, 511, 156, 152, 484, 90, 112, 407, 299, 286, 86, 159, 178, 255, 289, 245, 144, 400, 214, 168, 368, 363, 8, 358, 478, 136, 107, 292, 110, 445, 124, 175, 453, 233, 65, 346, 188, 124, 301, 36, 240, 244, 112, 110, 507, 312, 339, 384, 161, 372, 451, 428, 16, 392, 4, 107, 233, 392, 138, 438, 15, 261, 479, 71, 319]);

const Expected: Int32Array = new Int32Array([255, 17, 3, 129, 3, 255, 129, 129, 17, 1, 1, 1, 1, 1, 1, 1, 5, 17, 1, 17, 3, 1, 9, 3, 1, 1, 5, 1, 1, 129, 1, 5, 1, 1, 9, 3, 3, 1, 5, 1, 1, 9, 1, 1, 1, 17, 1, 1, 129, 1, 1, 1, 17, 1, 1, 1, 255, 1, 129, 1, 1, 1, 5, 5, 1, 129, 5, 1, 1]);

function Solve(x: Int32Array): number {
    let pattern: number = x[0];
    let symmetries: number = 0;
    for (let m: number = 0; (m < 8); (m = ((m + 1) | 0))) {
        let mapped: number = 0;
        for (let i: number = 0; (i < 9); (i = ((i + 1) | 0))) {
            if (((((pattern & (((1 << i) | 0))) | 0)) === 0)) {
                continue;
            }
            let u: number = ((i % 3) | 0);
            let v: number = ((i / 3) | 0);
            if (((((m & 1) | 0)) !== 0)) {
                (u = ((2 - u) | 0));
            }
            if (((((m & 2) | 0)) !== 0)) {
                (v = ((2 - v) | 0));
            }
            if (((((m & 4) | 0)) !== 0)) {
                (mapped = ((mapped | ((1 << ((((Math.imul(3, u) | 0) + v) | 0))) | 0)) | 0));
            }
            else {
                (mapped = ((mapped | ((1 << ((((Math.imul(3, v) | 0) + u) | 0))) | 0)) | 0));
            }
        }
        if ((mapped === pattern)) {
            (symmetries = ((symmetries | ((1 << m) | 0)) | 0));
        }
    }
    return symmetries;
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
