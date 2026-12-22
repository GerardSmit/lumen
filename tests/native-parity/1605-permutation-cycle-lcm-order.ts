const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 2, 3, 4, 5, 1, 2, 0, 4, 5, 3, 1, 0, 3, 4, 5, 2, 4, 1, 3, 2, 5, 0, 2, 3, 0, 5, 1, 4, 2, 3, 1, 5, 0, 4, 4, 2, 1, 3, 0, 5, 1, 5, 4, 3, 0, 2, 5, 3, 4, 1, 2, 0, 0, 4, 5, 1, 3, 2, 4, 0, 1, 3, 5, 2, 5, 4, 0, 3, 2, 1, 0, 2, 1, 5, 3, 4, 1, 5, 0, 4, 3, 2, 3, 4, 0, 2, 1, 5, 4, 1, 3, 0, 5, 2, 3, 5, 1, 2, 4, 0, 3, 5, 4, 2, 0, 1, 2, 0, 3, 4, 1, 5, 0, 1, 2, 5, 4, 3, 2, 5, 3, 0, 1, 4, 3, 1, 0, 2, 5, 4, 2, 1, 3, 0, 4, 5, 1, 2, 4, 0, 3, 5, 2, 1, 5, 4, 0, 3, 2, 3, 5, 0, 4, 1, 1, 2, 5, 3, 0, 4, 4, 2, 0, 1, 5, 3, 1, 2, 5, 4, 3, 0, 1, 2, 0, 5, 3, 4, 0, 5, 1, 4, 3, 2, 0, 5, 3, 4, 1, 2, 0, 2, 5, 1, 3, 4, 0, 2, 4, 3, 5, 1, 0, 2, 5, 4, 1, 3, 3, 1, 5, 2, 0, 4, 5, 2, 1, 4, 3, 0, 5, 2, 0, 1, 4, 3, 4, 3, 1, 0, 5, 2, 0, 5, 1, 4, 2, 3, 5, 3, 4, 2, 1, 0, 1, 4, 2, 0, 3, 5, 2, 4, 0, 3, 1, 5, 3, 4, 5, 2, 0, 1, 5, 4, 3, 2, 1, 0, 0, 3, 5, 4, 2, 1, 0, 1, 4, 2, 5, 3, 1, 0, 4, 2, 5, 3, 3, 5, 1, 4, 0, 2, 2, 1, 3, 4, 5, 0, 3, 2, 0, 5, 1, 4, 2, 0, 3, 4, 1, 5, 2, 3, 5, 1, 0, 4, 5, 0, 3, 1, 4, 2, 3, 0, 4, 2, 1, 5, 0, 1, 2, 4, 3, 5, 3, 0, 1, 2, 4, 5, 3, 1, 2, 5, 4, 0, 5, 2, 3, 1, 0, 4, 4, 2, 3, 0, 5, 1, 2, 5, 1, 3, 0, 4, 3, 1, 2, 4, 5, 0, 4, 2, 5, 1, 3, 0, 2, 0, 1, 3, 5, 4, 1, 3, 4, 5, 2, 0, 4, 0, 3, 5, 2, 1]);

const Expected: Int32Array = new Int32Array([1, 3, 4, 6, 4, 6, 2, 5, 2, 6, 5, 5, 6, 4, 6, 5, 5, 4, 5, 2, 3, 6, 3, 5, 5, 5, 5, 6, 4, 3, 6, 5, 5, 4, 5, 5, 2, 5, 6, 5, 4, 4, 2, 6, 2, 5, 4, 4, 3, 5, 6, 5, 4, 5, 5, 2, 4, 3, 3, 6, 5, 4, 6, 6, 4, 6]);

function Solve(x: Int32Array): number {
    let seen: number = 0;
    let total: number = 1;
    for (let root: number = 0; (root < 6); (root = ((root + 1) | 0))) {
        if (((((seen & (((1 << root) | 0))) | 0)) !== 0)) {
            continue;
        }
        let k: number = root;
        let count: number = 0;
        do {
            (seen = ((seen | ((1 << k) | 0)) | 0));
            (k = x[k]);
            (count = ((count + 1) | 0));
        }
        while ((k !== root));
        let a: number = total;
        let b: number = count;
        while ((b !== 0)) {
            let r: number = ((a % b) | 0);
            (a = b);
            (b = r);
        }
        (total = (Math.imul(((total / a) | 0), count) | 0));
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
