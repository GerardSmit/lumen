const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 8, 6, 0, 4, 6, ((-4) | 0), 4, ((-8) | 0), 4, 8, 4, ((-6) | 0), 7, 4, ((-3) | 0), 3, 2, 3, 3, 5, ((-3) | 0), 6, 6, ((-9) | 0), 4, 2, 9, 8, ((-7) | 0), ((-9) | 0), 3, 3, 2, 4, 1, 3, 3, ((-9) | 0), ((-3) | 0), 0, ((-6) | 0), 2, 6, 6, 3, 0, 5, 8, 6, ((-3) | 0), 1, 8, ((-2) | 0), ((-5) | 0), 3, ((-3) | 0), 3, 2, ((-9) | 0), 4, 7, ((-5) | 0), ((-2) | 0), 6, 9, 8, 4, 1, 9, 6, 1, 2, 8, ((-5) | 0), ((-7) | 0), 4, 5, 9, 0, ((-7) | 0), 8, 0, ((-8) | 0), ((-9) | 0), 0, 7, ((-8) | 0), 6, 8, 6, 8, ((-6) | 0), 0, 4, ((-4) | 0), 3, 4, 2, ((-6) | 0), 0]);

const Expected: Int32Array = new Int32Array([1, 48, 1, 3, 1, 2, 2, 3, 2, 4, 3, 4, 2, 2, 1, 1, 1, 6, 6, 3, 1, 3, 2, 5, 2, 6, 5, 1, 1, 1, 2, 7, 1, 1, 1]);

function Solve(x: Int32Array): number {
    let k: number = x[2];
    let matches: number = 0;
    let best: number = 32767;
    if ((k === 0)) {
        return 1;
    }
    for (let side: number = 0; (side < 6); (side = ((side + 1) | 0))) {
        for (let j: number = 0; (j < k); (j = ((j + 1) | 0))) {
            let a: number = 0;
            let b: number = 0;
            switch (side) {
                case 0:
                {
                    (a = ((k - j) | 0));
                    (b = j);
                    break;
                }
                case 1:
                {
                    (a = ((-j) | 0));
                    (b = k);
                    break;
                }
                case 2:
                {
                    (a = ((-k) | 0));
                    (b = ((k - j) | 0));
                    break;
                }
                case 3:
                {
                    (a = ((j - k) | 0));
                    (b = ((-j) | 0));
                    break;
                }
                case 4:
                {
                    (a = j);
                    (b = ((-k) | 0));
                    break;
                }
                default:
                {
                    (a = k);
                    (b = ((j - k) | 0));
                    break;
                }
            }
            let dq: number = ((x[0] - a) | 0);
            let dr: number = ((x[1] - b) | 0);
            let distance: number = (Math.max((Math.max((Math.abs(dq) | 0), (Math.abs(dr) | 0)) | 0), (Math.abs(((dq + dr) | 0)) | 0)) | 0);
            if ((distance < best)) {
                (best = distance);
                (matches = 0);
            }
            if ((distance === best)) {
                (matches = ((matches + 1) | 0));
            }
        }
    }
    return matches;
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
