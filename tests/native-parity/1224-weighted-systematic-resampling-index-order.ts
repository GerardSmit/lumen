const Width: number = 7;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 1, 1, 5, 0, 0, 0, 0, 1, 0, 8, 7, 0, 2, 0, 2, 0, 4, 0, 6, 1, 7, 5, 2, 1, 4, 3, 2, 2, 3, 7, 7, 4, 0, 6, 2, 3, 1, 1, 1, 2, 5, 2, 8, 1, 7, 7, 0, 0, 1, 8, 5, 1, 5, 6, 0, 7, 4, 2, 3, 5, 7, 7, 0, 8, 1, 5, 5, 5, 0, 6, 1, 7, 4, 7, 3, 5, 7, 8, 5, 6, 2, 1, 7, 0, 0, 2, 4, 6, 4, 0, 5, 2, 1, 2, 2, 1, 6, 1, 4, 6, 6, 5, 7, 7, 4, 2, 2, 3, 4, 4, 4, 0, 7, 4, 3, 3, 1, 8, 4, 3, 1, 4, 4, 1, 1, 4, 1, 0, 8, 4, 3, 2, 2, 6, 4, 7, 3, 7, 6, 7, 3, 6, 5, 3, 0, 8, 4, 1, 2, 8, 6, 5, 1, 0, 4, 6, 2, 0, 0, 7, 2, 7, 2, 3, 1, 7, 7, 3, 0, 4, 8, 6, 4, 7, 1, 4, 5, 6, 7, 1, 2, 4, 3, 1, 6, 2, 5, 7, 8, 3, 1, 2, 7, 1, 2, 7, 7, 2, 5, 2, 2, 3, 3, 0, 7, 1, 0, 1, 1, 4, 2, 8, 8, 0, 0, 2, 3, 7, 2, 4, 2, 2, 1, 7, 8, 5, 4, 3, 8, 4, 8, 0, 0, 2, 7, 4, 5, 1, 5, 8, 5, 6, 8, 0, 4, 4, 0, 4, 6, 5, 3, 0, 2, 7, 1, 7, 5, 0, 5, 2, 5, 4, 0, 1, 1, 6, 0, 3, 7, 0, 4, 0, 4, 3, 6, 3, 1, 1, 4, 0, 3, 1, 6, 6, 3, 8, 2, 4, 7, 1, 6, 0, 0, 8, 5, 7, 4, 3, 6, 5, 4, 7, 8, 6, 0, 1, 1, 4, 7, 8, 8, 7, 0, 7, 6, 8, 1, 3, 7, 5, 3, 5, 1, 6, 8, 5, 7, 6, 1, 4, 5, 5, 3, 6, 4, 2, 3, 2, 6, 4, 5, 6, 0, 1, 6, 7, 2, 6, 6, 2, 1, 1, 8, 1, 5, 0, 6, 4, 3, 7, 2, 7, 0, 4, 5, 7, 4, 1, 2, 1, 4, 4, 5, 1, 2, 2, 5, 4, 7, 8, 5, 4, 1, 4, 4, 6, 0, 8, 1, 2, 1, 3, 8, 7, 8, 5, 2, 4, 2, 3, 3, 6, 7, 3, 5, 6, 5, 7, 6, 1, 1, 7, 1, 3, 2, 6, 7, 0, 0, 7, 8, 8, 4, 1, 2, 7, 5, 3, 5, 8, 1, 1, 4, 5, 5, 7, 2, 0, 4, 1, 3, 5, 1, 8, 1]);

const Expected: Int32Array = new Int32Array([55, 144, 34, 3, 120, 2, 110, 4, 19, 47, 42, 80, 32, 7, 86, 17, 24, 31, 112, 115, 51, 121, 9, 18, 120, 82, 70, 10, 52, 1, 162, 36, 40, 8, 62, 28, 5, 32, 94, 22, 78, 5, 41, 75, 162, 25, 141, 50, 67, 92, 89, 98, 35, 3, 65, 122, 160, 86, 76, 78, 41, 126, 9, 117]);

function Solve(x: Int32Array): number {
    let sum: number = 0;
    for (let i: number = 0; (i < 5); (i = ((i + 1) | 0))) {
        (sum = ((sum + x[i]) | 0));
    }
    let n: number = x[5];
    let bin: number = 0;
    let threshold: number = (Math.imul((Math.imul(x[0], 8) | 0), n) | 0);
    let stat: number = 0;
    for (let k: number = 0; (k < n); (k = ((k + 1) | 0))) {
        let u: number = (Math.imul(((((Math.imul(8, k) | 0) + x[6]) | 0)), sum) | 0);
        while (((bin < 4) && (u >= threshold))) {
            (threshold = ((threshold + (Math.imul((Math.imul(x[(bin = ((bin + 1) | 0))], 8) | 0), n) | 0)) | 0));
        }
        (stat = ((stat + (Math.imul((((k + 1) | 0)), (((bin + 1) | 0))) | 0)) | 0));
    }
    return stat;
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
