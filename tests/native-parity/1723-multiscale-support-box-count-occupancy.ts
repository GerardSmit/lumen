const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 65535, 33825, 240, 257, 43690, 46299, 57285, 27189, 32491, 25138, 42416, 49502, 8183, 52505, 24747, 51350, 29948, 13175, 12744, 37034, 50681, 54216, 15187, 11068, 10822, 48363, 41044, 14309, 25227, 31254, 33361, 35240, 8401, 16687, 24798, 29704, 18537, 19150, 2132, 57699, 61801, 42879, 24278, 52694, 48517, 23784, 2837, 36931, 1234, 36353, 1756, 12183, 62949, 58279, 1062, 59548, 51359, 21739, 28541, 56780, 3809, 37512, 41758, 4901, 31453, 3546, 34290, 21633]);

const Expected: Int32Array = new Int32Array([0, 1057, 1168, 1092, 1092, 1090, 1160, 1162, 1163, 1160, 1164, 1126, 1159, 1160, 1164, 1160, 1159, 1127, 1162, 1130, 1094, 1158, 1162, 1128, 1161, 1160, 1158, 1163, 1157, 1162, 1159, 1160, 1157, 1158, 1125, 1159, 1160, 1125, 1126, 1160, 1124, 1160, 1161, 1164, 1162, 1162, 1161, 1160, 1158, 1157, 1125, 1125, 1159, 1162, 1163, 1162, 1124, 1160, 1129, 1161, 1164, 1130, 1159, 1125, 1160, 1126, 1163, 1160, 1160, 1157]);

function Solve(x: Int32Array): number {
    let occupied: number = 0;
    let small: number = 0;
    for (let p: number = 0; (p < 16); (p = ((p + 1) | 0))) {
        if (((((x[0] & (((1 << p) | 0))) | 0)) === 0)) {
            continue;
        }
        (occupied = ((occupied + 1) | 0));
        (small = ((small | ((1 << ((((Math.imul((((p / 8) | 0)), 2) | 0) + (((((p % 4) | 0)) / 2) | 0)) | 0))) | 0)) | 0));
    }
    let bins: number = 0;
    for (let p: number = small; (p !== 0); (p = ((p & ((p - 1) | 0)) | 0))) {
        (bins = ((bins + 1) | 0));
    }
    return ((((occupied + (Math.imul(32, bins) | 0)) | 0) + (((occupied === 0) ? 0 : 1024))) | 0);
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
