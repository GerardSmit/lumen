const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 0, 0, 0, 1, 0, 0, 1, 1, 0, 0, 7, 1, 0, 0, 8, 1, 0, 0, 9, 1, 0, 0, 4095, 1, 0, 0, 4096, 1, 0, 0, 4097, 2, 2, 5, 86, 3, 6, 6, 9639, 7, 7, 5, 14867, 2, 4, 6, 10643, 6, 5, 0, 11011, 7, 2, 4, 23511, 1, 5, 7, 1778, 7, 3, 5, 12442, 2, 5, 5, 4927, 6, 0, 7, 11801, 3, 3, 3, 14698, 2, 5, 7, 3723, 4, 3, 5, 12406, 1, 3, 5, 4334, 2, 4, 0, 24301, 2, 5, 1, 9556, 6, 4, 7, 23410, 6, 3, 5, 7338, 3, 4, 3, 6559, 6, 2, 5, 19297, 1, 4, 4, 4734, 4, 0, 3, 13329, 7, 4, 3, 15026, 6, 7, 4, 23620, 1, 1, 1, 478, 6, 3, 2, 135, 1, 1, 3, 18727, 5, 3, 2, 21721, 7, 0, 0, 10890, 3, 2, 3, 7838, 5, 5, 6, 3448, 3, 4, 1, 6100, 2, 2, 7, 11943, 7, 5, 5, 5911, 4, 2, 7, 14321, 1, 0, 7, 1472, 2, 7, 7, 21971, 2, 4, 1, 15149, 1, 1, 3, 14968, 6, 6, 7, 12787, 6, 3, 1, 23891, 3, 5, 0, 21289, 7, 1, 1, 7609, 7, 5, 1, 7560, 3, 5, 3, 22457, 7, 4, 1, 7012, 5, 7, 3, 17474, 2, 0, 3, 7537, 1, 7, 3, 16994, 3, 2, 6, 20262, 7, 4, 2, 12081, 3, 3, 1, 21287, 2, 1, 1, 9855, 6, 1, 0, 24850, 1, 1, 2, 7811]);

const Expected: Int32Array = new Int32Array([0, 1, 2, 2, 3, 16, 16, 17, 3, 15, 13, 17, 12, 15, 11, 12, 13, 13, 17, 12, 15, 16, 23, 17, 16, 11, 13, 15, 16, 15, 13, 16, 8, 3, 27, 17, 12, 14, 9, 13, 18, 10, 16, 12, 22, 19, 25, 13, 16, 19, 11, 11, 20, 10, 15, 16, 24, 19, 12, 19, 17, 17, 20]);

function Solve(x: Int32Array): number {
    let lo: number = 0;
    let hi: number = 128;
    while ((lo < hi)) {
        let m: number = (((((lo + hi) | 0)) / 2) | 0);
        let value: number = (Math.imul(((((Math.imul(((((Math.imul(x[0], m) | 0) + x[1]) | 0)), m) | 0) + x[2]) | 0)), m) | 0);
        if ((value < x[3])) {
            (lo = ((m + 1) | 0));
        }
        else {
            (hi = m);
        }
    }
    return lo;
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
