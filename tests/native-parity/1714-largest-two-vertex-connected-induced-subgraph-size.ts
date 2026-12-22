const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 19, 1023, 1022, 23, 424, 894, 81, 486, 981, 276, 190, 749, 52, 771, 551, 182, 645, 525, 1013, 712, 444, 764, 405, 884, 411, 687, 365, 729, 354, 918, 595, 726, 888, 528, 117, 438, 0, 680, 199, 375, 506, 750, 318, 26, 711, 864, 84, 708, 673, 504, 891, 77, 404, 680, 477, 352, 317, 678, 655, 452, 458, 671, 700, 234, 224, 289]);

const Expected: Int32Array = new Int32Array([0, 0, 3, 5, 5, 3, 0, 5, 0, 5, 5, 0, 4, 4, 0, 0, 3, 4, 0, 3, 5, 0, 5, 5, 4, 4, 4, 5, 4, 5, 0, 4, 3, 5, 4, 0, 3, 4, 0, 0, 3, 5, 5, 5, 5, 0, 5, 3, 0, 0, 0, 4, 5, 3, 0, 0, 5, 0, 5, 3, 4, 0, 3, 5, 3, 5, 0, 0]);

function Solve(x: Int32Array): number {
    let graph: Int32Array = new Int32Array(5);
    for (let i: number = 0; (i < 5); (i = ((i + 1) | 0))) {
        (graph[i] = 0);
    }
    let bit: number = 0;
    for (let i: number = 0; (i < 5); (i = ((i + 1) | 0))) {
        for (let j: number = ((i + 1) | 0); (j < 5); (j = ((j + 1) | 0)), (bit = ((bit + 1) | 0))) {
            if (((((x[0] & (((1 << bit) | 0))) | 0)) !== 0)) {
                (graph[i] = ((graph[i] | ((1 << j) | 0)) | 0));
                (graph[j] = ((graph[j] | ((1 << i) | 0)) | 0));
            }
        }
    }
    let best: number = 0;
    for (let mask: number = 1; (mask < 32); (mask = ((mask + 1) | 0))) {
        let n: number = 0;
        for (let i: number = mask; (i !== 0); (i = ((i & ((i - 1) | 0)) | 0))) {
            (n = ((n + 1) | 0));
        }
        if (((n < 3) || (n <= best))) {
            continue;
        }
        let good: number = 1;
        for (let remove: number = 0; (remove < 5); (remove = ((remove + 1) | 0))) {
            if (((((mask & (((1 << remove) | 0))) | 0)) === 0)) {
                continue;
            }
            let allowed: number = ((mask ^ (((1 << remove) | 0))) | 0);
            let seen: number = ((allowed & ((-allowed) | 0)) | 0);
            for (let pass: number = 0; (pass < 4); (pass = ((pass + 1) | 0))) {
                for (let i: number = 0; (i < 5); (i = ((i + 1) | 0))) {
                    if (((((seen & (((1 << i) | 0))) | 0)) !== 0)) {
                        (seen = ((seen | ((allowed & graph[i]) | 0)) | 0));
                    }
                }
            }
            if ((seen !== allowed)) {
                (good = 0);
                break;
            }
        }
        if ((good !== 0)) {
            (best = n);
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
