const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 70, 49, 71, 40, 69, 41, 71, 48, 62, 42, 41, 75, 56, 78, 61, 44, 53, 70, 53, 57, 52, 52, 80, 70]);

const Expected: Int32Array = new Int32Array([1, 5, 13, 29, 49, 81, 113, 149, 197, 253, 317, 377, 441, 529, 613, 709, 797, 901, 1009, 1129, 1257, 1373, 1517, 1653, 1793, 1961, 2121, 2289, 2453, 2629, 2821, 3001, 3209, 3409, 3625, 3853, 4053, 4293, 4513, 4777, 15373, 7525, 15813, 5025, 14949, 5261, 15813, 7213, 12061, 5525, 5261, 17665, 9845, 19109, 11681, 6077, 8809, 15373, 8809, 10189, 8497, 8497, 20081, 15373]);

function Solve(x: Int32Array): number {
    let r: number = x[0];
    let xPos: number = r;
    let quadrant: number = 0;
    for (let y: number = 1; (y <= r); (y = ((y + 1) | 0))) {
        while (((((Math.imul(xPos, xPos) | 0) + (Math.imul(y, y) | 0)) | 0) > (Math.imul(r, r) | 0))) {
            (xPos = ((xPos - 1) | 0));
        }
        (quadrant = ((quadrant + ((xPos + 1) | 0)) | 0));
    }
    return ((1 + (Math.imul(4, quadrant) | 0)) | 0);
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
