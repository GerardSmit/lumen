const Width: number = 8;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 1, 2, 2, 0, 1, 2, 3, 4, 5, 6, 7, 1, 2, 3, 1, 2, 3, 1, 2, 0, 3, 3, 0, 2, 0, 1, 2, 0, 3, 2, 3, 1, 3, 0, 0, 1, 3, 2, 2, 1, 1, 1, 0, 1, 0, 1, 2, 0, 0, 0, 0, 2, 2, 1, 2, 1, 0, 2, 2, 2, 3, 2, 1, 2, 1, 1, 2, 2, 0, 1, 1, 2, 1, 1, 3, 1, 2, 0, 0, 3, 3, 0, 2, 3, 1, 0, 3, 3, 2, 2, 3, 2, 0, 3, 0, 3, 3, 1, 2, 2, 1, 1, 1, 2, 2, 0, 3, 3, 1, 3, 3, 3, 2, 3, 3, 2, 2, 0, 2, 0, 3, 2, 2, 1, 2, 2, 2, 3, 2, 3, 1, 3, 3, 2, 2, 0, 3, 2, 3, 3, 2, 0, 1, 1, 2, 0, 2, 1, 1, 3, 1, 3, 2, 0, 1, 0, 0, 3, 2, 3, 0, 3, 3, 3, 3, 0, 3, 1, 2, 1, 3, 1, 2, 2, 1, 3, 1, 3, 3, 2, 2, 1, 2, 2, 3, 0, 1, 2, 0, 2, 3, 2, 2, 3, 1, 3, 0, 2, 1, 0, 1, 1, 3, 3, 3, 3, 3, 3, 1, 0, 3, 1, 2, 2, 2, 1, 0, 1, 0, 3, 3, 0, 1, 1, 3, 3, 1, 0, 2, 3, 2, 1, 2, 2, 2, 0, 0, 2, 3, 2, 3, 1, 0, 3, 0, 3, 3, 0, 0, 2, 1, 1, 1, 1, 2, 3, 3, 2, 2, 0, 0, 0, 1, 3, 2, 1, 1, 3, 0, 3, 3, 0, 0, 0, 0, 2, 2, 0, 1, 3, 3, 0, 0, 1, 2, 1, 1, 1, 3, 1, 0, 2, 0, 2, 3, 3, 0, 3, 2, 1, 3, 0, 2, 1, 3, 2, 3, 1, 1, 1, 2, 2, 0, 2, 2, 3, 3, 1, 2, 0, 1, 1, 1, 3, 0, 1, 3, 1, 1, 1, 0, 0, 2, 1, 2, 0, 0, 1, 3, 3, 2, 1, 2, 3, 3, 3, 3, 2, 3, 0, 0, 2, 0, 1, 2, 3, 2, 3, 0, 3, 1, 2, 2, 2, 3, 3, 3, 1, 0, 3, 1, 0, 3, 1, 2, 0, 3, 1, 0, 0, 1, 0, 0, 3, 0, 0, 0, 3, 2, 2, 3, 0, 0, 2, 1, 3, 1, 3, 1, 1, 3, 0, 3, 2, 2, 0, 1, 1, 1, 0, 1, 3, 2, 2, 0, 3, 2, 2, 1, 0, 1, 2, 3, 2, 0, 2, 2, 3, 1, 0, 0, 1, 2, 3, 1, 0, 0, 2, 0, 0, 3, 0, 3, 3, 0, 0, 3, 0, 2, 1, 1, 1, 3, 0, 1, 2, 2, 0, 1, 3, 3, 1, 0, 2, 1, 3, 2, 2, 1, 3, 0, 2, 0, 2, 1, 1, 3, 0, 2, 1, 2, 1, 1, 0, 3, 2, 1, 0, 1, 2, 1, 1, 2, 3, 1, 2, 3, 2, 2, 0, 3, 3, 2, 1, 1, 0, 3, 0, 1, 0, 3, 2, 3, 1, 3]);

const Expected: Int32Array = new Int32Array([4, 2, 0, 3, 1, 1, 1, 2, 2, 2, 2, 1, 1, 2, 1, 2, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 1, 2, 2, 2, 1, 2, 2, 1, 1, 2, 1, 1, 1, 2, 2, 1, 1, 1, 2, 1, 1, 2, 3, 2, 1, 2, 2, 3, 1, 2, 2, 2, 2, 1, 2, 2, 2, 3, 2, 1]);

function Before(x: Int32Array, a: number, b: number): number {
    while ((((a < 8) && (b < 8)) && (x[a] === x[b]))) {
        (a = ((a + 1) | 0));
        (b = ((b + 1) | 0));
    }
    if (((a === 8) || (b === 8))) {
        return ((a === 8) ? 1 : 0);
    }
    return ((x[a] < x[b]) ? 1 : 0);
}

function Solve(x: Int32Array): number {
    let order: Int32Array = new Int32Array(8);
    for (let i: number = 0; (i < 8); (i = ((i + 1) | 0))) {
        let at: number = i;
        while (((at > 0) && (Before(x, i, order[((at - 1) | 0)]) !== 0))) {
            (order[at] = order[((at - 1) | 0)]);
            (at = ((at - 1) | 0));
        }
        (order[at] = i);
    }
    let best: number = 0;
    for (let i: number = 0; (i < 8); (i = ((i + 1) | 0))) {
        let u: number = order[i];
        let common: number = ((8 - u) | 0);
        for (let j: number = ((i + 1) | 0); (j < 8); (j = ((j + 1) | 0))) {
            let v: number = order[j];
            let p: number = 0;
            while ((((p < common) && (((v + p) | 0) < 8)) && (x[((u + p) | 0)] === x[((v + p) | 0)]))) {
                (p = ((p + 1) | 0));
            }
            (common = p);
            if ((common <= best)) {
                break;
            }
            (best = (Math.max(best, (Math.min(common, (Math.abs(((v - u) | 0)) | 0)) | 0)) | 0));
        }
    }
    return best;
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
