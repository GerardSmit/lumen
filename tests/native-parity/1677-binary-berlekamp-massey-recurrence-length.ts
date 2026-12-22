const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 1023, 341, 512, 466, 885, 65, 457, 612, 46, 197, 132, 931, 269, 166, 765, 904, 876, 170, 764, 112, 720, 476, 282, 198, 127, 594, 602, 135, 708, 772, 976, 577, 485, 412, 816, 699, 226, 947, 771, 582, 546, 1011, 67, 78, 470, 644, 771, 789, 545, 577, 93, 246, 362, 40, 356, 175, 775, 738, 860, 999, 376, 334, 186, 610, 492, 518]);

const Expected: Int32Array = new Int32Array([0, 1, 1, 2, 10, 4, 5, 6, 5, 5, 6, 6, 5, 6, 5, 5, 6, 5, 3, 8, 6, 5, 5, 5, 4, 4, 7, 4, 5, 5, 5, 6, 5, 6, 6, 5, 5, 5, 5, 5, 7, 5, 4, 5, 5, 6, 6, 5, 7, 5, 5, 6, 6, 5, 5, 6, 4, 5, 6, 5, 6, 6, 4, 7, 5, 5, 5, 7]);

function Solve(x: Int32Array): number {
    let last: number = 1;
    let poly: number = 1;
    let length: number = 0;
    let since: number = 1;
    let seq: number = x[0];
    for (let i: number = 0; (i < 10); (i = ((i + 1) | 0))) {
        let d: number = (((((seq >> i) | 0)) & 1) | 0);
        for (let j: number = 1; (j <= length); (j = ((j + 1) | 0))) {
            (d = ((d ^ (Math.imul(((((((poly >> j) | 0)) & 1) | 0)), ((((((seq >> (((i - j) | 0))) | 0)) & 1) | 0))) | 0)) | 0));
        }
        if ((d === 0)) {
            (since = ((since + 1) | 0));
            continue;
        }
        let save: number = poly;
        (poly = ((poly ^ ((last << since) | 0)) | 0));
        if (((Math.imul(2, length) | 0) <= i)) {
            (length = ((((i + 1) | 0) - length) | 0));
            (last = save);
            (since = 1);
        }
        else {
            (since = ((since + 1) | 0));
        }
    }
    return length;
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
