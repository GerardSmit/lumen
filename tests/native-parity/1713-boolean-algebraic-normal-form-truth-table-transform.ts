const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 2, 65535, 32768, 43690, 24308, 43228, 56942, 933, 60911, 27965, 10292, 54769, 47851, 23465, 41504, 33089, 50206, 13966, 61295, 23477, 12832, 58897, 5429, 64238, 38662, 2304, 30791, 4871, 22410, 61808, 19614, 17137, 1819, 1426, 60004, 25480, 9804, 32681, 10803, 15797, 51532, 36273, 1447, 64439, 32360, 64844, 26311, 15554, 8032, 29680, 32310, 61046, 1322, 32651, 58878, 23983, 45715, 30583, 40008, 3483, 64742, 3093, 35089, 25019, 28119, 3270]);

const Expected: Int32Array = new Int32Array([0, 65535, 43690, 1, 32768, 2, 732, 23796, 53390, 17939, 43761, 12523, 46236, 27887, 53053, 47703, 10912, 16447, 37406, 22638, 32881, 3811, 23200, 35087, 41059, 15374, 36710, 30464, 16729, 15513, 2978, 32656, 6814, 34287, 46125, 59866, 28332, 15624, 17028, 54871, 34565, 2275, 45956, 5167, 35513, 33865, 38632, 12164, 57305, 65258, 33120, 54544, 18486, 63734, 45442, 56413, 11774, 47665, 24357, 9, 31816, 5805, 53894, 34755, 63503, 37389, 61993, 25126]);

function Solve(x: Int32Array): number {
    let result: number = x[0];
    (result = ((result ^ (((((result & 21845) | 0)) << 1) | 0)) | 0));
    (result = ((result ^ (((((result & 13107) | 0)) << 2) | 0)) | 0));
    (result = ((result ^ (((((result & 3855) | 0)) << 4) | 0)) | 0));
    (result = ((result ^ (((((result & 255) | 0)) << 8) | 0)) | 0));
    return result;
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
