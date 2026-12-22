const Width: number = 5;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 1, 2, 4, 8, 1, 2, 4, 8, 16, 2, 1, 0, 4, 1, 17, 25, 27, 8, 13, 28, 15, 19, 17, 16, 24, 24, 5, 3, 2, 15, 1, 15, 7, 12, 26, 21, 9, 13, 15, 29, 9, 19, 15, 27, 26, 23, 1, 3, 5, 22, 15, 3, 11, 25, 21, 18, 25, 29, 25, 10, 25, 14, 26, 19, 8, 20, 25, 12, 11, 28, 10, 6, 29, 25, 15, 27, 5, 24, 22, 23, 9, 3, 29, 8, 20, 14, 2, 2, 13, 28, 19, 9, 21, 0, 21, 25, 27, 3, 20, 12, 27, 18, 29, 13, 16, 9, 17, 11, 11, 12, 28, 18, 26, 11, 10, 2, 19, 7, 25, 8, 23, 0, 23, 24, 3, 24, 29, 22, 28, 28, 1, 13, 20, 1, 27, 10, 28, 25, 12, 23, 18, 18, 21, 9, 0, 11, 18, 5, 13, 5, 28, 19, 15, 12, 30, 4, 24, 4, 31, 19, 30, 6, 21, 9, 10, 14, 17, 29, 16, 4, 8, 31, 13, 19, 10, 16, 6, 26, 23, 6, 19, 17, 7, 30, 8, 7, 27, 0, 29, 25, 30, 19, 18, 16, 17, 27, 19, 18, 13, 14, 16, 29, 13, 0, 14, 18, 8, 27, 31, 11, 5, 19, 4, 31, 30, 23, 19, 5, 28, 12, 22, 26, 10, 13, 22, 0, 23, 6, 21, 4, 23, 1, 6, 31, 30, 4, 29, 14, 24, 30, 17, 5, 19, 8, 1, 0, 29, 29, 16, 17, 21, 27, 16, 23, 22, 29, 27, 27, 31, 11, 6, 13, 20, 1, 9, 14, 28, 17, 8, 19, 2, 11, 6, 12, 3, 31, 18, 24, 13, 19, 3, 20, 27, 14, 3, 20, 21, 22, 29, 2, 17, 10, 2, 9, 22, 12, 13, 29, 17, 24, 13, 26, 20, 18]);

const Expected: Int32Array = new Int32Array([15, 21, 0, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 22, 0, 0, 0, 0, 0, 16, 0, 0, 0, 0, 26, 0, 0, 0, 0, 0, 0, 0, 22, 0, 0, 15, 0, 0, 0, 0, 18, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

function Solve(x: Int32Array): number {
    let wins: number = 0;
    let loses: number = 0;
    for (let pass: number = 0; (pass < 6); (pass = ((pass + 1) | 0))) {
        for (let u: number = 0; (u < 5); (u = ((u + 1) | 0))) {
            let bit: number = ((1 << u) | 0);
            if ((((((((wins | loses) | 0)) & bit) | 0)) !== 0)) {
                continue;
            }
            let edges: number = x[u];
            if (((((edges & loses) | 0)) !== 0)) {
                (wins = ((wins | bit) | 0));
            }
            else {
                if (((((edges & ((~wins) | 0)) | 0)) === 0)) {
                    (loses = ((loses | bit) | 0));
                }
            }
        }
    }
    let summary: number = 0;
    for (let u: number = 0; (u < 5); (u = ((u + 1) | 0))) {
        (summary = ((summary + (Math.imul((((u + 1) | 0)), ((((Math.imul(2, ((((((wins >> u) | 0)) & 1) | 0))) | 0) + ((((((loses >> u) | 0)) & 1) | 0))) | 0))) | 0)) | 0));
    }
    return summary;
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
