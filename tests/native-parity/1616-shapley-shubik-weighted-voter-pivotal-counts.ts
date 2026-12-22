const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 1, 1, 3, 1, 2, 3, 4, 5, 1, 1, 2, 3, 4, 5, 16, 0, 0, 0, 0, 8, 7, 2, 2, 1, 5, 1, 3, 0, 7, 6, 6, 2, 15, 4, 3, 2, 4, 4, 7, 3, 2, 6, 7, 6, 15, 7, 3, 2, 7, 5, 2, 2, 1, 6, 3, 6, 3, 2, 0, 6, 2, 7, 13, 1, 4, 0, 1, 7, 7, 4, 5, 2, 5, 6, 12, 1, 3, 4, 6, 6, 5, 3, 3, 5, 2, 1, 10, 1, 4, 3, 1, 7, 17, 2, 5, 0, 5, 5, 2, 5, 7, 7, 2, 2, 13, 0, 6, 5, 5, 5, 12, 7, 4, 3, 0, 1, 6, 3, 2, 3, 2, 0, 16, 4, 0, 1, 0, 1, 19, 6, 6, 4, 0, 0, 17, 4, 7, 0, 0, 3, 13, 0, 5, 6, 0, 1, 12, 4, 4, 5, 0, 6, 6, 5, 6, 2, 5, 3, 8, 5, 4, 1, 0, 0, 7, 7, 0, 7, 2, 1, 7, 5, 4, 2, 3, 4, 2, 3, 6, 2, 6, 1, 7, 7, 7, 7, 3, 4, 12, 2, 3, 2, 3, 2, 14, 1, 5, 7, 3, 4, 1, 0, 6, 6, 6, 3, 13, 1, 5, 3, 4, 1, 12, 5, 3, 7, 6, 7, 17, 3, 7, 7, 0, 1, 16, 5, 2, 0, 2, 4, 12, 3, 1, 6, 4, 6, 2, 2, 6, 6, 3, 2, 8, 1, 5, 3, 0, 3, 6, 4, 2, 1, 3, 0, 2, 3, 1, 1, 0, 3, 3, 2, 4, 2, 1, 6, 19, 7, 6, 2, 6, 6, 9, 2, 3, 3, 6, 0, 3, 4, 5, 2, 3, 4, 9, 7, 3, 4, 5, 5, 10, 0, 5, 4, 1, 0, 2, 3, 5, 7, 4, 3, 10, 1, 1, 3, 1, 0, 2, 3, 1, 5, 4, 7, 3, 5, 6, 2, 1, 0, 13, 3, 4, 7, 2, 7, 1, 3, 1, 6, 2, 3, 12, 4, 4, 6, 2, 2, 4, 2, 0, 0, 2, 7, 19, 0, 2, 0, 3, 7, 1, 5, 4, 6, 1, 3, 18, 4, 3, 4, 0, 5, 4, 4, 0, 7, 6, 5, 6, 1, 3, 6, 2, 0, 17, 3, 5, 0, 6, 5, 19]);

const Expected: Int32Array = new Int32Array([360, 360, 0, 600, 370, 360, 360, 410, 360, 450, 480, 600, 400, 480, 320, 0, 360, 290, 420, 180, 0, 0, 0, 320, 400, 420, 350, 180, 240, 360, 360, 300, 0, 360, 420, 360, 400, 240, 360, 390, 330, 350, 280, 360, 0, 340, 360, 340, 330, 300, 360, 320, 390, 240, 360, 360, 270, 0, 440, 330, 360, 410, 0, 360]);

function Solve(x: Int32Array): number {
    let fact: Int32Array = new Int32Array(5);
    (fact[0] = 1);
    for (let k: number = 1; (k < 5); (k = ((k + 1) | 0))) {
        (fact[k] = (Math.imul(k, fact[((k - 1) | 0)]) | 0));
    }
    let total: number = 0;
    for (let voter: number = 0; (voter < 5); (voter = ((voter + 1) | 0))) {
        for (let subset: number = 0; (subset < 32); (subset = ((subset + 1) | 0))) {
            if (((((subset & (((1 << voter) | 0))) | 0)) !== 0)) {
                continue;
            }
            let m: number = 0;
            let sum: number = 0;
            for (let i: number = 0; (i < 5); (i = ((i + 1) | 0))) {
                if (((((subset & (((1 << i) | 0))) | 0)) !== 0)) {
                    (m = ((m + 1) | 0));
                    (sum = ((sum + x[i]) | 0));
                }
            }
            if (((sum < x[5]) && (((sum + x[voter]) | 0) >= x[5]))) {
                (total = ((total + (Math.imul((Math.imul((((voter + 1) | 0)), fact[m]) | 0), fact[((4 - m) | 0)]) | 0)) | 0));
            }
        }
    }
    return total;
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
