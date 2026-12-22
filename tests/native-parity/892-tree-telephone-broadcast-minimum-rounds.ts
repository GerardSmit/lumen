const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 0, 1, 2, 2, 0, 1, 0, 1, 0, 3, 3, 2, 0, 0, 0, 3, 1, 2, 0, 0, 0, 3, 2, 4, 0, 0, 0, 0, 1, 1, 0, 0, 1, 3, 2, 4, 0, 1, 0, 3, 4, 3, 0, 0, 1, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 1, 4, 0, 1, 1, 1, 2, 1, 0, 0, 1, 0, 4, 3, 0, 0, 0, 2, 4, 4, 0, 1, 0, 0, 3, 4, 0, 0, 2, 2, 3, 4, 0, 1, 0, 3, 4, 1, 0, 0, 2, 0, 3, 2, 0, 1, 1, 0, 2, 3, 0, 1, 1, 1, 1, 1, 0, 0, 1, 0, 1, 3, 0, 0, 0, 2, 3, 3, 0, 0, 2, 0, 0, 5, 0, 0, 0, 2, 2, 0, 0, 1, 1, 2, 3, 1, 0, 0, 2, 1, 1, 4, 0, 0, 0, 1, 1, 0, 0, 1, 1, 3, 4, 3, 0, 1, 1, 2, 4, 3, 0, 1, 0, 2, 1, 4, 0, 0, 0, 2, 0, 3, 0, 0, 2, 1, 0, 1, 0, 0, 0, 3, 2, 0, 0, 0, 1, 0, 1, 1, 0, 0, 0, 1, 4, 5, 0, 1, 0, 0, 0, 3, 0, 1, 2, 1, 3, 4, 0, 1, 2, 3, 1, 2, 0, 0, 0, 1, 3, 4, 0, 0, 0, 1, 1, 3, 0, 1, 2, 3, 1, 3, 0, 0, 1, 0, 3, 1, 0, 0, 0, 2, 1, 1, 0, 0, 1, 3, 3, 4, 0, 0, 1, 1, 0, 4, 0, 0, 1, 3, 1, 1, 0, 1, 1, 3, 1, 1, 0, 0, 1, 2, 2, 1, 0, 1, 2, 3, 1, 0, 0, 0, 2, 2, 4, 4, 0, 0, 2, 2, 3, 3, 0, 0, 0, 2, 0, 3, 0, 1, 2, 0, 1, 3, 0, 1, 1, 2, 4, 3, 0, 0, 0, 3, 4, 2, 0, 0, 0, 0, 4, 1, 0, 1, 0, 0, 4, 5, 0, 1, 1, 0, 3, 0, 0, 0, 1, 0, 3, 2, 0, 1, 0, 2, 1, 3, 0, 1, 1, 3, 2, 0]);

const Expected: Int32Array = new Int32Array([6, 6, 4, 4, 4, 3, 4, 4, 3, 4, 5, 3, 5, 3, 4, 4, 4, 4, 3, 4, 6, 3, 3, 4, 4, 4, 3, 4, 4, 4, 4, 4, 3, 4, 4, 4, 4, 4, 4, 3, 3, 5, 3, 3, 4, 3, 4, 5, 4, 4, 4, 4, 4, 4, 4, 3, 4, 3, 3, 3, 3, 4]);

function Solve(x: Int32Array): number {
    let rounds: Int32Array = new Int32Array(7);
    let calls: Int32Array = new Int32Array(6);
    for (let root: number = 6; (root >= 0); (root = ((root - 1) | 0))) {
        let count: number = 0;
        for (let child: number = ((root + 1) | 0); (child < 7); (child = ((child + 1) | 0))) {
            if ((x[((child - 1) | 0)] !== root)) {
                continue;
            }
            let value: number = rounds[child];
            let p: number = (count++);
            while (((p > 0) && (calls[((p - 1) | 0)] < value))) {
                (calls[p] = calls[((p - 1) | 0)]);
                (p = ((p - 1) | 0));
            }
            (calls[p] = value);
        }
        let time: number = 0;
        for (let i: number = 0; (i < count); (i = ((i + 1) | 0))) {
            (time = (Math.max(time, ((((calls[i] + i) | 0) + 1) | 0)) | 0));
        }
        (rounds[root] = time);
    }
    return rounds[0];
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
