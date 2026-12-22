const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([5, 4, 2, 1, 5, 4, 2, 3, 5, 4, 3, 3, 5, 0, 0, 3, 3, 0, 0, 1, 3, 1024, 2, 2, 7, 841, 1, 3, 7, 4, 2, 3, 5, 1369, 2, 2, 7, 962, 3, 4, 5, 900, 0, 2, 5, 2025, 0, 4, 5, 325, 3, 2, 3, 2026, 0, 1, 5, 257, 1, 3, 5, 17, 4, 2, 5, 2025, 0, 4, 3, 1850, 1, 4, 5, 197, 4, 1, 5, 1764, 2, 4, 3, 5, 2, 1, 7, 626, 4, 1, 3, 441, 0, 3, 3, 961, 1, 1, 5, 785, 3, 1, 5, 1156, 4, 1, 5, 256, 1, 2, 5, 484, 2, 4, 5, 1849, 3, 4, 3, 197, 2, 4, 7, 784, 0, 1, 5, 1682, 1, 2, 7, 36, 6, 3, 3, 2209, 2, 4, 5, 5, 2, 1, 5, 362, 4, 4, 7, 785, 0, 3, 3, 197, 2, 1, 3, 362, 1, 2, 3, 626, 1, 2, 3, 1600, 1, 4, 3, 1156, 1, 2, 5, 1369, 2, 2, 3, 5, 2, 1, 3, 400, 2, 1, 5, 784, 3, 1, 3, 677, 2, 1, 3, 961, 1, 3, 5, 1025, 2, 2, 5, 26, 0, 2, 3, 49, 1, 3, 7, 2116, 4, 1, 5, 400, 0, 3, 7, 2116, 4, 1, 7, 0, 0, 3, 5, 729, 2, 1, 7, 1601, 5, 1, 3, 1600, 1, 2, 5, 400, 0, 4, 7, 325, 4, 1, 7, 225, 1, 3, 5, 1369, 2, 2, 5, 2210, 2, 2, 5, 1, 1, 3, 7, 1156, 6, 2]);

const Expected: Int32Array = new Int32Array([2, 2, 123, ((-1) | 0), 0, 5, 29, 2, 12, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 42, ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), 4, 16, 22, 43, ((-1) | 0), 0, ((-1) | 0), 6, 47, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 40, 7, 12, ((-1) | 0), 2, 3, ((-1) | 0), 4, ((-1) | 0), ((-1) | 0), 7, 4, ((-1) | 0), 4, ((-1) | 0), 2, ((-1) | 0), 4, ((-1) | 0), ((-1) | 0), 15, 12, ((-1) | 0), 1, 34]);

function Solve(x: Int32Array): number {
    let p: number = x[0];
    let root: number = x[2];
    let mod: number = p;
    if ((((((((Math.imul(root, root) | 0) - x[1]) | 0)) % p) | 0) !== 0)) {
        return ((-1) | 0);
    }
    if ((x[3] === 1)) {
        return root;
    }
    if ((root === 0)) {
        return ((-1) | 0);
    }
    for (let i: number = 1; (i < x[3]); (i = ((i + 1) | 0))) {
        let correction: number = (((((x[1] - (Math.imul(root, root) | 0)) | 0)) / mod) | 0);
        let k: number = 0;
        while ((((((((Math.imul((Math.imul(2, root) | 0), k) | 0) - correction) | 0)) % p) | 0) !== 0)) {
            (k = ((k + 1) | 0));
        }
        (root = ((root + (Math.imul(k, mod) | 0)) | 0));
        (mod = (Math.imul(mod, p) | 0));
    }
    return root;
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
