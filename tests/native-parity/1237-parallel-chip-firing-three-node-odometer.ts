const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 3, 0, 0, 1, 3, 0, 0, 2, 2, 2, 2, 4, 9, 8, 6, 9, 1, 3, 9, 2, 6, 5, 3, 8, 5, 2, 0, 4, 3, 0, 4, 2, 7, 1, 2, 9, 9, 5, 4, 9, 8, 9, 4, 1, 7, 8, 9, 7, 4, 6, 8, 6, 9, 1, 4, 7, 6, 6, 4, 1, 3, 1, 6, 1, 0, 3, 4, 8, 5, 3, 9, 2, 8, 0, 6, 4, 2, 5, 0, 1, 6, 8, 2, 9, 7, 3, 1, 9, 4, 2, 4, 0, 7, 2, 4, 7, 1, 9, 1, 0, 7, 7, 5, 7, 4, 2, 0, 6, 3, 2, 8, 4, 2, 2, 6, 7, 9, 6, 5, 6, 9, 1, 0, 1, 1, 9, 1, 6, 6, 9, 6, 3, 3, 8, 6, 4, 1, 6, 1, 2, 5, 0, 4, 3, 9, 6, 3, 5, 5, 7, 0, 1, 3, 1, 8, 4, 0, 5, 9, 9, 7, 8, 8, 7, 2, 5, 9, 4, 4, 6, 5, 4, 8, 7, 8, 4, 7, 7, 3, 9, 8, 4, 6, 2, 9, 7, 2, 2, 9, 3, 6, 3, 0, 4, 7, 6, 5, 7, 5, 0, 5, 1, 8, 7, 3, 8, 6, 7, 9, 1, 8, 4, 6, 1, 6, 3, 5, 5, 9, 9, 5, 5, 4, 5, 8, 2, 6, 1, 8, 3, 4, 5, 7, 6, 1, 1, 8, 0, 6, 7, 6, 2, 6, 7, 5, 4, 5, 6, 8, 3, 2, 7, 8, 2, 6, 9]);

const Expected: Int32Array = new Int32Array([0, 4369, 4369, 49698, 112265, 22563, 99158, 37666, 21282, 103205, 111705, 13464, 88455, 75876, 82744, 13414, 9522, 95010, 26933, 46375, 8769, 111238, 107302, 1060, 87079, 401, 87415, 49953, 51235, 87586, 75113, 4391, 66162, 38550, 50819, 16962, 33572, 62313, 8804, 46898, 108610, 88199, 51538, 50532, 51320, 111479, 26184, 25209, 38457, 71218, 1397, 83764, 87683, 46904, 34101, 112981, 62549, 13864, 62520, 9046, 83239, 87590, 75077, 86584, 112168]);

function Solve(x: Int32Array): number {
    let a: number = x[0];
    let b: number = x[1];
    let c: number = x[2];
    let sum: number = 0;
    for (let t: number = 0; (t < x[3]); (t = ((t + 1) | 0))) {
        let f: number = ((a >= 2) ? 1 : 0);
        let g: number = ((b >= 2) ? 1 : 0);
        let h: number = ((c >= 2) ? 1 : 0);
        if (((((((f | g) | 0) | h) | 0)) === 0)) {
            break;
        }
        (a = ((a + ((((g + h) | 0) - (Math.imul(2, f) | 0)) | 0)) | 0));
        (b = ((b + ((((f + h) | 0) - (Math.imul(2, g) | 0)) | 0)) | 0));
        (c = ((c + ((((f + g) | 0) - (Math.imul(2, h) | 0)) | 0)) | 0));
        (sum = ((sum + ((((f + g) | 0) + h) | 0)) | 0));
    }
    return ((((((a + (Math.imul(16, b) | 0)) | 0) + (Math.imul(256, c) | 0)) | 0) + (Math.imul(4096, sum) | 0)) | 0);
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
