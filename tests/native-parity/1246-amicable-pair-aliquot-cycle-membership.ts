const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 2, 6, 28, 220, 284, 1184, 1210, 2620, 2924, 5020, 5564, 2885, 2966, 3584, 5171, 3495, 3438, 3527, 326, 3601, 5900, 741, 5364, 5077, 728, 4912, 442, 2986, 995, 3358, 2272, 349, 197, 5563, 2714, 1661, 3322, 1867, 4839, 75, 2230, 3398, 1802, 5999, 4271, 3680, 1774, 3451, 2367, 3629, 445, 4368, 164, 4075, 5216, 1419, 2275, 2207, 5575, 3099, 5198, 195, 5384]);

const Expected: Int32Array = new Int32Array([0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

function Aliquot(n: number): number {
    if ((n <= 1)) {
        return 0;
    }
    let sum: number = 1;
    for (let i: number = 2; ((Math.imul(i, i) | 0) <= n); (i = ((i + 1) | 0))) {
        if ((((n % i) | 0) !== 0)) {
            continue;
        }
        (sum = ((sum + i) | 0));
        if ((i !== ((n / i) | 0))) {
            (sum = ((sum + ((n / i) | 0)) | 0));
        }
    }
    return sum;
}

function Solve(x: Int32Array): number {
    let x0: number = x[0];
    let other: number = Aliquot(x0);
    return ((((other !== x0) && (x0 > 0)) && (Aliquot(other) === x0)) ? 1 : 0);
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
