const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 0, 2, 0, 0, 0, 2, 2, 2, 2, 5, 0, 3, 6, 2, 2, 5, 0, 3, 5, 2, 5, 4, 6, 6, 6, 3, 3, 5, 6, 0, 6, 3, 1, 4, 3, 1, 0, 3, 3, 5, 3, 4, 0, 4, 5, 2, 4, 6, 4, 0, 1, 1, 4, 1, 5, 4, 2, 1, 0, 5, 5, 6, 5, 2, 4, 2, 6, 0, 6, 5, 0, 0, 2, 3, 6, 5, 3, 6, 4, 2, 2, 1, 2, 6, 2, 5, 6, 3, 4, 5, 5, 3, 5, 4, 6, 2, 2, 2, 4, 0, 2, 6, 6, 6, 2, 6, 0, 2, 4, 5, 2, 2, 5, 6, 4, 0, 3, 1, 5, 2, 3, 4, 1, 3, 1, 4, 5, 5, 0, 3, 2, 1, 1, 4, 3, 6, 0, 3, 0, 1, 5, 4, 4, 0, 4, 1, 6, 2, 3, 3, 3, 3, 2, 5, 2, 0, 4, 1, 6, 0, 1, 0, 1, 6, 2, 4, 0, 3, 2, 1, 1, 2, 1, 3, 2, 1, 3, 0, 2, 4, 0, 1, 0, 4, 3, 4, 3, 4, 4, 3, 2, 2, 0, 4, 1, 2, 2, 5, 0, 6, 2, 5, 6, 1, 1, 1, 6, 4, 4, 4, 1, 3, 5, 4, 2, 0, 4, 6, 5, 3, 1, 5, 3, 4, 6, 5, 1, 6, 1, 3, 6, 5, 2, 0, 0, 3, 4, 4, 6, 1, 5, 3, 2, 2, 3, 5, 1, 1, 6, 2, 6, 1, 2]);

const Expected: Int32Array = new Int32Array([0, 4, 0, 1, 0, 0, 1, 3, 3, 3, 1, 1, 1, 3, 3, 1, 1, 3, 3, 3, 1, 3, 3, 1, 3, 3, 3, 1, 3, 0, 0, 1, 1, 1, 3, 3, 1, 1, 3, 1, 3, 1, 1, 1, 1, 1, 3, 1, 1, 3, 3, 1, 1, 1, 3, 1, 1, 3, 3, 1, 3, 1, 3, 0, 1, 1]);

function Solve(x: Int32Array): number {
    let count: number = 0;
    let parity: number = 0;
    let large: number = 0;
    for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
        (parity = ((parity ^ x[i]) | 0));
        if ((x[i] > 1)) {
            (large = ((large + 1) | 0));
        }
    }
    for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
        for (let t: number = 0; (t < x[i]); (t = ((t + 1) | 0))) {
            let remainLarge: number = ((((large - (((x[i] > 1) ? 1 : 0))) | 0) + (((t > 1) ? 1 : 0))) | 0);
            let p: number = ((((parity ^ x[i]) | 0) ^ t) | 0);
            if (((remainLarge === 0) ? (p === 1) : (p === 0))) {
                (count = ((count + 1) | 0));
            }
        }
    }
    return count;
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
