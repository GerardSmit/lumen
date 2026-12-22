const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 2, 3, 5, 6, 9, 10, 120, 121, 1952, 1953, 840, 304, 1081, 1010, 964, 903, 1857, 570, 1628, 644, 1740, 374, 416, 388, 545, 75, 403, 1371, 1339, 1171, 1565, 756, 147, 1880, 711, 885, 1549, 669, 352, 1755, 361, 755, 1308, 1634, 495, 1715, 1157, 756, 1275, 698, 1377, 1445, 1701, 986, 1284, 178, 466, 1445]);

const Expected: Int32Array = new Int32Array([0, 64, 65, 128, 130, 192, 195, 256, 960, 961, 3965, 3968, 2580, 1540, 2944, 2836, 2770, 2688, 3867, 2121, 3616, 2254, 3741, 1687, 1802, 1738, 2065, 713, 1753, 3309, 3277, 3051, 3545, 2447, 1035, 3890, 2376, 2648, 3529, 2307, 1665, 3756, 1674, 2446, 3233, 3622, 1950, 3716, 3037, 2447, 3200, 2336, 3315, 3406, 3696, 2792, 3209, 1159, 1921, 3406]);

function Solve(x: Int32Array): number {
    let left: number = 0;
    let right: number = 64;
    while ((((left + 1) | 0) < right)) {
        let m: number = (((((left + right) | 0)) / 2) | 0);
        if (((((Math.imul(m, (((m + 1) | 0))) | 0) / 2) | 0) <= x[0])) {
            (left = m);
        }
        else {
            (right = m);
        }
    }
    return (((((Math.imul(left, 64) | 0) + x[0]) | 0) - (((Math.imul(left, (((left + 1) | 0))) | 0) / 2) | 0)) | 0);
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
