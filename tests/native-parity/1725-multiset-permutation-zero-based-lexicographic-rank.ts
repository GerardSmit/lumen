const Width: number = 7;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 1, 0, 1, 0, 1, 0, 1, 3, 3, 3, 2, 2, 1, 0, 0, 0, 4, 0, 6, 3, 0, 1, 1, 4, 3, 1, 0, 2, 2, 4, 4, 6, 2, 2, 0, 5, 0, 2, 5, 6, 6, 2, 3, 4, 5, 2, 0, 5, 3, 5, 0, 6, 6, 6, 3, 3, 2, 0, 4, 4, 6, 2, 6, 5, 4, 1, 0, 6, 1, 0, 0, 4, 5, 4, 4, 5, 2, 0, 3, 1, 2, 2, 5, 0, 5, 5, 0, 1, 6, 4, 2, 2, 6, 6, 4, 2, 2, 2, 1, 5, 3, 3, 0, 6, 1, 3, 5, 4, 0, 1, 2, 3, 1, 1, 3, 3, 0, 5, 0, 1, 6, 1, 3, 3, 1, 0, 2, 5, 0, 4, 1, 5, 2, 6, 6, 0, 5, 2, 0, 4, 5, 6, 2, 3, 0, 2, 6, 2, 6, 2, 3, 3, 5, 5, 5, 3, 1, 6, 2, 3, 5, 1, 0, 3, 6, 0, 5, 6, 3, 5, 2, 4, 6, 1, 5, 5, 4, 5, 1, 0, 3, 0, 3, 0, 0, 4, 4, 4, 2, 5, 5, 6, 0, 3, 3, 0, 2, 2, 2, 4, 0, 3, 6, 3, 0, 3, 0, 0, 0, 3, 1, 2, 4, 6, 4, 4, 1, 3, 0, 2, 0, 3, 1, 0, 1, 3, 5, 2, 1, 2, 3, 2, 5, 3, 3, 2, 1, 0, 5, 6, 3, 2, 4, 2, 1, 4, 6, 6, 6, 3, 1, 6, 4, 3, 5, 1, 4, 4, 2, 2, 4, 1, 0, 2, 1, 1, 5, 5, 0, 1, 5, 2, 4, 5, 0, 2, 6, 5, 4, 3, 0, 2, 2, 6, 2, 0, 4, 1, 6, 0, 4, 2, 0, 6, 1, 3, 3, 3, 6, 0, 1, 4, 4, 6, 4, 0, 0, 1, 3, 3, 6, 4, 4, 5, 0, 2, 6, 3, 3, 1, 6, 5, 3, 4, 2, 0, 1, 3, 6, 1, 5, 5, 4, 3, 1, 1, 6, 5, 2, 6, 3, 0, 6, 3, 5, 2, 3, 0, 0, 3, 2, 3, 0, 1, 5, 4, 6, 1, 2, 5, 4, 2, 1, 6, 0, 5, 3, 1, 4, 2, 0, 4, 2, 6, 2, 4, 4, 2, 4, 2, 0, 4, 5, 0, 0, 3, 2, 4, 1, 5, 5, 4, 2, 5, 2, 2, 3, 4, 2, 5, 5, 1, 6, 0, 0, 3, 5, 2, 1, 5, 2, 4, 5, 0, 1, 4, 3, 2, 4, 2, 2, 1, 6, 2, 0, 1, 4, 4, 0, 2, 4, 6, 0, 1, 2, 2, 2, 4, 5, 1, 0, 5, 2, 6, 5, 4, 5, 4, 6, 3, 5, 6, 3, 4, 6]);

const Expected: Int32Array = new Int32Array([0, 0, 20, 419, 41, 296, 197, 275, 583, 189, 100, 1037, 34, 258, 1925, 59, 457, 1776, 259, 227, 613, 1220, 864, 150, 858, 378, 934, 1195, 183, 506, 216, 26, 35, 341, 141, 719, 2144, 86, 530, 346, 724, 1463, 52, 494, 140, 327, 294, 319, 1608, 179, 680, 345, 1682, 146, 683, 86, 308, 398, 103, 993, 276, 25, 708, 784, 425, 208, 270]);

function Solve(x: Int32Array): number {
    let counts: Int32Array = new Int32Array(7);
    let fact: Int32Array = new Int32Array(8);
    for (let i: number = 0; (i < 7); (i = ((i + 1) | 0))) {
        (counts[i] = 0);
    }
    (fact[0] = 1);
    for (let i: number = 1; (i < 8); (i = ((i + 1) | 0))) {
        (fact[i] = (Math.imul(i, fact[((i - 1) | 0)]) | 0));
    }
    for (let i: number = 0; (i < 7); (i = ((i + 1) | 0))) {
        (counts[x[i]] = ((counts[x[i]] + 1) | 0));
    }
    let rank: number = 0;
    for (let i: number = 0; (i < 7); (i = ((i + 1) | 0))) {
        let choice: number = x[i];
        for (let k: number = 0; (k < choice); (k = ((k + 1) | 0))) {
            if ((counts[k] === 0)) {
                continue;
            }
            (counts[k] = ((counts[k] - 1) | 0));
            let div: number = 1;
            for (let a: number = 0; (a < 7); (a = ((a + 1) | 0))) {
                (div = (Math.imul(div, fact[counts[a]]) | 0));
            }
            (rank = ((rank + ((fact[((6 - i) | 0)] / div) | 0)) | 0));
            (counts[k] = ((counts[k] + 1) | 0));
        }
        (counts[choice] = ((counts[choice] - 1) | 0));
    }
    return rank;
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
