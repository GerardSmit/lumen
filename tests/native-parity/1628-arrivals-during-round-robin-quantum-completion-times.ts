const Width: number = 9;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 1, 2, 3, 4, 1, 0, 1, 2, 3, 5, 4, 3, 2, 2, 9, 9, 9, 9, 1, 1, 1, 1, 8, 5, 8, 4, 5, 4, 3, 7, 7, 3, 1, 4, 4, 4, 3, 5, 2, 5, 3, 0, 5, 0, 5, 5, 6, 2, 6, 2, 0, 8, 6, 5, 2, 6, 7, 5, 3, 2, 1, 5, 9, 2, 1, 4, 7, 3, 2, 9, 0, 4, 3, 1, 4, 3, 2, 4, 5, 4, 9, 5, 4, 2, 8, 3, 3, 5, 1, 0, 2, 6, 5, 6, 4, 7, 4, 0, 3, 6, 2, 4, 8, 2, 3, 2, 7, 9, 1, 4, 1, 7, 3, 8, 2, 4, 0, 4, 8, 4, 8, 3, 2, 9, 9, 2, 4, 2, 6, 4, 2, 9, 0, 6, 1, 2, 8, 5, 2, 2, 9, 7, 9, 7, 4, 5, 5, 8, 5, 2, 2, 6, 6, 4, 5, 3, 6, 2, 2, 2, 6, 2, 5, 8, 2, 5, 1, 1, 1, 0, 9, 4, 6, 4, 6, 1, 7, 6, 8, 2, 3, 5, 2, 4, 4, 7, 1, 0, 2, 7, 4, 1, 3, 4, 8, 9, 8, 9, 6, 7, 8, 3, 3, 9, 2, 9, 5, 5, 7, 5, 2, 2, 5, 2, 5, 4, 8, 7, 7, 5, 4, 5, 4, 5, 9, 7, 2, 2, 5, 2, 3, 1, 6, 5, 6, 3, 7, 8, 5, 4, 6, 5, 9, 7, 6, 2, 1, 4, 3, 5, 0, 1, 5, 1, 1, 8, 5, 5, 6, 3, 2, 8, 3, 3, 5, 5, 1, 1, 0, 5, 6, 1, 8, 7, 4, 8, 3, 5, 5, 5, 7, 4, 4, 4, 1, 2, 8, 7, 1, 6, 1, 3, 4, 0, 7, 3, 6, 1, 8, 5, 8, 4, 2, 9, 5, 7, 5, 3, 7, 3, 2, 2, 6, 8, 7, 7, 6, 1, 7, 4, 2, 4, 2, 0, 6, 4, 6, 4, 2, 5, 4, 0, 0, 2, 8, 7, 8, 2, 0, 2, 1, 1, 1, 5, 4, 6, 3, 7, 8, 2, 6, 1, 2, 6, 7, 4, 4, 4, 0, 1, 6, 4, 3, 3, 3, 8, 8, 7, 5, 4, 5, 4, 3, 2, 2, 2, 4, 2, 4, 3, 6, 1, 5, 7, 0, 0, 0, 8, 1, 6, 6, 3, 9, 1, 2, 3, 3, 3, 3, 4, 4, 9, 6, 4, 0, 6, 4, 1, 2, 5, 6, 9, 1, 3, 4, 8, 5, 4, 1, 5, 8, 4, 2, 4, 2, 2, 3, 5, 5, 7, 5, 7, 2, 1, 2, 5, 3, 4, 4, 4, 1, 8, 7, 1, 6, 1, 8, 6, 2, 8, 5, 2, 1, 6, 4, 3, 2, 4, 4, 2, 2, 1, 3, 2, 0, 4, 0, 7, 4, 3, 5, 7, 3, 1, 7, 3, 4, 4, 4, 6, 3, 2, 3, 4, 1, 1, 6, 7, 4, 4, 4, 0, 8, 4, 9, 6, 2, 4, 8, 4, 5, 5, 8, 1, 4, 3, 6, 6, 4, 9, 6, 8, 5, 5, 1, 3, 7, 2, 7, 7, 1, 5, 7, 1, 3, 3, 4, 5, 1, 8, 9, 4, 1, 2, 5, 1, 2, 7, 5, 1, 1, 1, 8, 3, 1, 8, 2, 6, 6, 1, 7, 5, 5, 5, 9, 2, 8, 6, 6, 2, 2, 6, 1, 8, 4, 7, 3, 8, 2, 4, 3, 4]);

const Expected: Int32Array = new Int32Array([75, 117, 120, 230, 123, 133, 179, 99, 89, 169, 147, 120, 108, 213, 126, 113, 239, 169, 176, 155, 114, 60, 260, 145, 243, 141, 195, 159, 98, 115, 164, 152, 98, 177, 171, 199, 142, 211, 122, 151, 80, 148, 112, 117, 87, 59, 142, 78, 114, 144, 118, 75, 139, 147, 114, 138, 149, 168, 86, 114, 81, 162, 132, 96]);

function Solve(x: Int32Array): number {
    let work: Int32Array = new Int32Array(4);
    let fifo: Int32Array = new Int32Array(40);
    for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
        (work[i] = x[((4 + i) | 0)]);
    }
    let ready: number = 0;
    let use: number = 0;
    let tail: number = 0;
    let t: number = 0;
    let result: number = 0;
    let finished: number = 0;
    while ((finished < 4)) {
        if ((use === tail)) {
            let next: number = 99;
            for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
                if (((((ready & (((1 << i) | 0))) | 0)) === 0)) {
                    (next = (Math.min(next, x[i]) | 0));
                }
            }
            (t = next);
            for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
                if ((x[i] === t)) {
                    (ready = ((ready | ((1 << i) | 0)) | 0));
                    (fifo[(tail++)] = i);
                }
            }
        }
        let u: number = fifo[(use++)];
        let run: number = (Math.min(work[u], x[8]) | 0);
        let end: number = ((t + run) | 0);
        for (let r: number = ((t + 1) | 0); (r <= end); (r = ((r + 1) | 0))) {
            for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
                if ((x[i] === r)) {
                    (ready = ((ready | ((1 << i) | 0)) | 0));
                    (fifo[(tail++)] = i);
                }
            }
        }
        (work[u] = ((work[u] - run) | 0));
        if ((work[u] === 0)) {
            (result = ((result + (Math.imul((((u + 1) | 0)), end) | 0)) | 0));
            (finished = ((finished + 1) | 0));
        }
        else {
            (fifo[(tail++)] = u);
        }
        (t = end);
    }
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
