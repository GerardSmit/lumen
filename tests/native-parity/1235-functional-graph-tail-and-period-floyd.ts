const Width: number = 7;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 0, 0, 1, 2, 3, 4, 5, 5, 0, 2, 2, 5, 0, 2, 2, 4, 1, 2, 4, 4, 2, 0, 0, 2, 0, 5, 3, 4, 3, 0, 0, 4, 2, 3, 4, 1, 2, 3, 2, 0, 2, 5, 3, 3, 1, 5, 0, 3, 3, 0, 5, 0, 5, 3, 4, 2, 3, 5, 5, 0, 3, 0, 2, 1, 5, 2, 0, 2, 5, 2, 3, 2, 1, 1, 0, 5, 3, 4, 1, 1, 1, 5, 0, 4, 3, 2, 5, 1, 0, 4, 5, 4, 2, 4, 1, 0, 5, 2, 1, 2, 4, 4, 3, 1, 2, 1, 5, 3, 1, 4, 2, 1, 3, 2, 5, 2, 1, 0, 4, 3, 3, 0, 3, 1, 2, 5, 5, 5, 3, 5, 0, 5, 1, 4, 5, 5, 2, 0, 4, 4, 4, 1, 5, 0, 1, 3, 0, 0, 2, 0, 0, 4, 0, 3, 1, 3, 2, 4, 5, 0, 3, 1, 3, 3, 0, 2, 2, 3, 2, 5, 1, 4, 0, 1, 4, 5, 3, 4, 1, 0, 0, 4, 3, 3, 2, 4, 4, 1, 3, 0, 4, 4, 0, 3, 1, 1, 2, 5, 0, 3, 5, 1, 0, 5, 3, 1, 0, 0, 2, 0, 5, 2, 0, 3, 2, 3, 4, 0, 5, 0, 0, 3, 1, 0, 4, 1, 4, 5, 1, 4, 4, 2, 4, 3, 2, 2, 2, 4, 2, 3, 2, 4, 5, 4, 1, 4, 5, 1, 1, 5, 5, 4, 5, 3, 0, 2, 2, 3, 4, 3, 4, 2, 2, 4, 4, 3, 2, 0, 3, 1, 1, 2, 0, 5, 4, 1, 1, 5, 3, 0, 3, 5, 5, 5, 3, 5, 2, 3, 1, 2, 5, 1, 2, 1, 4, 0, 4, 0, 2, 4, 4, 5, 2, 5, 1, 3, 3, 4, 5, 3, 4, 4, 0, 2, 5, 3, 5, 4, 3, 0, 2, 0, 1, 2, 4, 1, 0, 1, 5, 0, 3, 1, 3, 5, 5, 3, 2, 3, 0, 4, 4, 3, 3, 5, 3, 1, 4, 4, 3, 4, 1, 0, 4, 3, 3, 5, 4, 3, 4, 0, 2, 3, 5, 2, 1, 4, 0, 2, 0, 5, 2, 1, 1, 1, 3, 0, 0, 2, 5, 2, 2, 5, 1, 1, 3, 1, 4, 3, 5, 1, 1, 2, 0, 0, 4, 0, 0, 1, 1, 5, 4, 0, 3, 3, 2, 3, 2, 0, 3, 5, 0, 5, 4, 3, 1, 0, 1, 4, 4, 5, 0, 5, 0, 0, 2, 1, 0, 4, 4, 2, 3, 5, 0, 5, 1, 0]);

const Expected: Int32Array = new Int32Array([1, 6, 41, 10, 18, 25, 1, 3, 3, 11, 3, 1, 1, 33, 18, 3, 12, 17, 3, 1, 3, 33, 18, 9, 6, 9, 17, 17, 3, 27, 2, 10, 9, 9, 1, 9, 10, 9, 1, 18, 33, 9, 10, 19, 1, 1, 5, 10, 9, 10, 1, 17, 1, 12, 17, 11, 18, 4, 3, 1, 10, 9, 9, 5]);

function Solve(x: Int32Array): number {
    let start: number = x[6];
    let slow: number = start;
    let fast: number = start;
    do {
        (slow = x[slow]);
        (fast = x[x[fast]]);
    }
    while ((slow !== fast));
    let tail: number = 0;
    for ((slow = start); (slow !== fast); (tail = ((tail + 1) | 0))) {
        (slow = x[slow]);
        (fast = x[fast]);
    }
    let length: number = 1;
    for ((fast = x[slow]); (fast !== slow); (fast = x[fast])) {
        (length = ((length + 1) | 0));
    }
    return (((Math.imul(8, tail) | 0) + length) | 0);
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
