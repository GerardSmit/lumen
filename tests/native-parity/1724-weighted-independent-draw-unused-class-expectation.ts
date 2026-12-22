const Width: number = 5;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 1, 1, 1, 2, 4, 2, 1, 1, 5, 2, 3, 4, 1, 4, 0, 0, 4, 1, 3, 0, 0, 4, 1, 2, 4, 1, 1, 0, 2, 4, 0, 2, 4, 3, 2, 1, 4, 0, 5, 2, 4, 4, 1, 5, 0, 2, 3, 1, 5, 4, 0, 0, 4, 4, 2, 4, 2, 1, 5, 3, 2, 0, 1, 0, 1, 1, 3, 3, 2, 3, 1, 3, 4, 1, 0, 3, 0, 3, 1, 3, 2, 0, 3, 0, 2, 3, 1, 4, 0, 0, 1, 0, 2, 4, 1, 2, 4, 0, 2, 0, 0, 0, 0, 1, 0, 4, 4, 1, 3, 2, 2, 1, 3, 2, 4, 3, 2, 0, 4, 0, 1, 4, 4, 4, 4, 1, 1, 1, 3, 2, 0, 3, 0, 0, 0, 4, 3, 2, 3, 1, 4, 2, 4, 4, 0, 2, 0, 1, 4, 0, 1, 2, 2, 3, 4, 0, 0, 1, 2, 0, 2, 2, 3, 2, 1, 1, 0, 0, 4, 4, 0, 3, 4, 0, 2, 0, 3, 1, 2, 3, 2, 3, 1, 5, 4, 3, 2, 2, 0, 4, 3, 3, 3, 1, 0, 1, 2, 4, 1, 0, 3, 1, 3, 5, 3, 2, 0, 1, 1, 0, 0, 2, 1, 5, 3, 1, 2, 4, 2, 0, 4, 2, 2, 3, 4, 4, 1, 0, 0, 0, 1, 1, 0, 0, 3, 3, 4, 2, 4, 1, 0, 2, 4, 5, 4, 2, 4, 0, 1, 3, 2, 0, 3, 1, 1, 0, 4, 0, 5, 4, 3, 1, 2, 5, 2, 4, 2, 3, 0, 2, 1, 4, 3, 4, 2, 0, 3, 0, 3, 4, 1, 0, 0, 1, 2, 4, 2, 2, 0, 2, 2, 4, 4, 4, 2, 2, 3, 0, 2, 1, 4, 0, 1, 5, 1, 3, 0, 4, 4, 0, 2, 3, 0, 2, 2, 3, 0, 2, 2, 1, 0, 0, 0, 5]);

const Expected: Int32Array = new Int32Array([512, 384, 288, 165, 183, 322, 343, 320, 248, 212, 153, 200, 272, 150, 512, 296, 384, 384, 512, 512, 282, 310, 512, 261, 292, 212, 232, 251, 512, 248, 186, 282, 248, 343, 300, 272, 512, 305, 141, 512, 384, 384, 202, 384, 273, 294, 252, 512, 512, 168, 212, 384, 384, 297, 148, 512, 183, 291, 384, 512, 174, 300, 231, 230, 322, 300, 384]);

function Solve(x: Int32Array): number {
    let s: number = ((((((x[0] + x[1]) | 0) + x[2]) | 0) + x[3]) | 0);
    let total: number = 0;
    let den: number = 1;
    if ((s === 0)) {
        return 512;
    }
    for (let k: number = 0; (k < x[4]); (k = ((k + 1) | 0))) {
        (den = (Math.imul(den, s) | 0));
    }
    for (let j: number = 0; (j < 4); (j = ((j + 1) | 0))) {
        let v: number = 1;
        for (let k: number = 0; (k < x[4]); (k = ((k + 1) | 0))) {
            (v = (Math.imul(v, ((s - x[j]) | 0)) | 0));
        }
        (total = ((total + v) | 0));
    }
    return (((Math.imul(128, total) | 0) / den) | 0);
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
