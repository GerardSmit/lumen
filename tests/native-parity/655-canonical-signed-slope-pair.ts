const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 2, 5, 0, 6, ((-4) | 0), ((-6) | 0), 4, ((-19) | 0), ((-19) | 0), 18, 30, ((-5) | 0), 14, 13, 18, 23, 27, ((-8) | 0), ((-8) | 0), 15, 19, 20, ((-22) | 0), 18, 28, 21, ((-4) | 0), 29, ((-13) | 0), ((-24) | 0), 11, ((-31) | 0), ((-15) | 0), ((-26) | 0), 1, ((-24) | 0), 30, ((-25) | 0), 16, 21, 21, 25, ((-15) | 0), ((-1) | 0), 22, 27, ((-5) | 0), ((-20) | 0), ((-27) | 0), 10, 20, 13, 31, 15, ((-14) | 0), ((-31) | 0), ((-7) | 0), 24, 32, 26, 27, 12, 26, 20, ((-27) | 0), ((-13) | 0), ((-25) | 0), ((-10) | 0), ((-20) | 0), ((-3) | 0), ((-30) | 0), 4, ((-26) | 0), ((-1) | 0), 23, 12, ((-30) | 0), ((-7) | 0), 25, ((-20) | 0), 18, ((-15) | 0), 1, ((-23) | 0), ((-23) | 0), 4, 5, 32, 4, ((-5) | 0), 9, ((-21) | 0), 2, ((-9) | 0), ((-5) | 0), 29, 31, 30, ((-22) | 0), 24, 14, 17, ((-29) | 0), 11, ((-27) | 0), 20, 28, 6, 12, 27, 1, 27, ((-9) | 0), 16, ((-11) | 0), ((-9) | 0), 2]);

const Expected: Int32Array = new Int32Array([1, 64, 190, 190, 65, 197, 306, 850, 1499, 65, 979, 629, 590, 1340, 1843, 1525, 1999, 1663, 251, 1584, 65, 317, 42, 1723, 1307, 66, 863, 946, 1991, 196, 1691, 397, 1253, 857, 66, 74, 115, 41, 123, 423, 631, 959, 65, 261, 513, 311, 1342, 581, 1887, 949, 775, 1059, 677, 327, 66, 1729, 191, 1013, 574]);

function Solve(x: Int32Array): number {
    let dx: number = x[0];
    let dy: number = x[1];
    if ((dx === 0)) {
        return 1;
    }
    if ((dx < 0)) {
        (dx = ((-dx) | 0));
        (dy = ((-dy) | 0));
    }
    let a: number = dx;
    let b: number = (Math.abs(dy) | 0);
    while ((b !== 0)) {
        let r: number = ((a % b) | 0);
        (a = b);
        (b = r);
    }
    return (((Math.imul(64, (((dx / a) | 0))) | 0) + ((dy / a) | 0)) | 0);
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
