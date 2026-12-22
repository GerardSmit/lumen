const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 16, 3, 32768, 5, 4460, 1, 19884, 4, 7101, 0, 25116, 3, 26220, 0, 14809, 5, 28865, 1, 27792, 1, 32759, 0, 15902, 5, 26365, 1, 24504, 6, 29981, 2, 23151, 0, 10720, 5, 29510, 5, 28681, 6, 23698, 4, 879, 0, 26756, 2, 3592, 4, 5395, 1, 31979, 4, 2450, 2, 24737, 0, 26240, 1, 11397, 1, 6645, 0, 4980, 5, 29670, 5, 9264, 6, 13027, 6, 26927, 2, 29643, 0, 9381, 3, 23446, 0, 26535, 0, 19962, 1, 4961, 2, 11529, 0, 22559, 5, 10203, 1, 32554, 4, 2985, 5, 19653, 4, 4314, 3, 16989, 2, 710, 4, 11521, 0, 20550, 4, 32140, 6, 21723, 4, 24068, 2, 11460, 2, 21969, 4, 23137, 5, 13310, 1, 4416, 2, 4593, 4, 28658, 1, 28507, 1]);

const Expected: Int32Array = new Int32Array([0, 2, 6, 14, 18, 20, 20, 7, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0]);

function Solve(x: Int32Array): number {
    let ways: Int32Array = new Int32Array(224);
    for (let i: number = 0; (i < 224); (i = ((i + 1) | 0))) {
        (ways[i] = 0);
    }
    (ways[0] = 1);
    (ways[7] = 1);
    for (let y: number = 0; (y < 4); (y = ((y + 1) | 0))) {
        for (let xPos: number = 0; (xPos < 4); (xPos = ((xPos + 1) | 0))) {
            let cell: number = (((Math.imul(4, y) | 0) + xPos) | 0);
            if (((cell === 0) || ((((x[0] & (((1 << cell) | 0))) | 0)) !== 0))) {
                continue;
            }
            for (let turn: number = 0; (turn <= x[1]); (turn = ((turn + 1) | 0))) {
                if ((xPos > 0)) {
                    (ways[(((Math.imul(14, cell) | 0) + turn) | 0)] = ((ways[(((Math.imul(14, cell) | 0) + turn) | 0)] + ways[(((Math.imul(14, (((cell - 1) | 0))) | 0) + turn) | 0)]) | 0));
                    if (((turn > 0) && (cell !== 1))) {
                        (ways[(((Math.imul(14, cell) | 0) + turn) | 0)] = ((ways[(((Math.imul(14, cell) | 0) + turn) | 0)] + ways[(((((Math.imul(14, (((cell - 1) | 0))) | 0) + turn) | 0) + 6) | 0)]) | 0));
                    }
                }
                if ((y > 0)) {
                    (ways[(((((Math.imul(14, cell) | 0) + turn) | 0) + 7) | 0)] = ((ways[(((((Math.imul(14, cell) | 0) + turn) | 0) + 7) | 0)] + ways[(((((Math.imul(14, (((cell - 4) | 0))) | 0) + turn) | 0) + 7) | 0)]) | 0));
                    if (((turn > 0) && (cell !== 4))) {
                        (ways[(((((Math.imul(14, cell) | 0) + turn) | 0) + 7) | 0)] = ((ways[(((((Math.imul(14, cell) | 0) + turn) | 0) + 7) | 0)] + ways[(((((Math.imul(14, (((cell - 4) | 0))) | 0) + turn) | 0) - 1) | 0)]) | 0));
                    }
                }
            }
        }
    }
    let total: number = 0;
    for (let turn: number = 0; (turn <= x[1]); (turn = ((turn + 1) | 0))) {
        (total = ((total + ((ways[((210 + turn) | 0)] + ways[((217 + turn) | 0)]) | 0)) | 0));
    }
    return total;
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
