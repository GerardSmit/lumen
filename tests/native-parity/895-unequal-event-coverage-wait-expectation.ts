const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 1, 1, 1, 3, 3, 2, 4, 1, 1, 5, 2, 1, 4, 5, 2, 1, 5, 4, 4, 3, 3, 4, 2, 3, 3, 4, 3, 1, 5, 1, 5, 1, 3, 5, 3, 5, 5, 3, 4, 4, 5, 5, 1, 2, 2, 5, 5, 5, 1, 1, 2, 1, 3, 5, 4, 3, 1, 5, 5, 2, 4, 3, 4, 2, 5, 1, 2, 2, 4, 4, 4, 5, 2, 5, 4, 1, 1, 3, 1, 1, 4, 5, 4, 5, 5, 2, 3, 4, 1, 4, 5, 1, 1, 3, 1, 1, 4, 3, 5, 5, 2, 3, 3, 4, 1, 5, 4, 2, 1, 3, 2, 4, 1, 3, 1, 5, 5, 2, 1, 3, 3, 2, 2, 2, 5, 1, 5, 3, 4, 5, 4, 3, 2, 2, 5, 2, 3, 1, 3, 4, 4, 5, 1, 4, 2, 5, 1, 3, 5, 4, 3, 4, 4, 2, 4, 5, 2, 4, 3, 3, 2, 2, 2, 3, 5, 4, 4, 4, 1, 1, 4, 2, 2, 2, 2, 4, 2, 4, 2, 2, 3, 3, 2, 4, 4, 4, 3, 5, 5, 1, 3, 3, 4, 2, 2, 2, 2, 1, 2, 1, 3, 1, 4, 4, 1, 5, 1, 5, 4, 1, 5, 4, 3, 1, 4, 5, 1, 1, 3, 3, 2, 4, 3, 5, 2, 4, 4, 4, 1, 3, 1, 1, 4, 3, 3, 2, 3, 1, 2, 2, 3]);

const Expected: Int32Array = new Int32Array([100, 150, 153, 173, 186, 103, 110, 176, 185, 108, 105, 155, 207, 135, 176, 125, 119, 140, 120, 201, 167, 101, 148, 201, 167, 124, 154, 173, 148, 188, 136, 123, 176, 119, 121, 164, 173, 188, 102, 126, 110, 121, 174, 140, 113, 113, 113, 107, 154, 100, 135, 184, 196, 176, 201, 136, 119, 174, 167, 105, 127]);

function Solve(x: Int32Array): number {
    let total: number = ((((((x[0] + x[1]) | 0) + x[2]) | 0) + x[3]) | 0);
    let scaled: number = 0;
    let common: number = 232792560;
    for (let mask: number = 1; (mask < 16); (mask = ((mask + 1) | 0))) {
        let sum: number = 0;
        let count: number = 0;
        for (let j: number = 0; (j < 4); (j = ((j + 1) | 0))) {
            if (((((mask & (((1 << j) | 0))) | 0)) !== 0)) {
                (sum = ((sum + x[j]) | 0));
                (count = ((count + 1) | 0));
            }
        }
        let q: number = ((common / sum) | 0);
        (scaled = ((scaled + (((((count & 1) | 0)) !== 0) ? q : ((-q) | 0))) | 0));
    }
    let expected: number = ((scaled / (((common / 12) | 0))) | 0);
    let remainder: number = ((scaled % (((common / 12) | 0))) | 0);
    let num: number = (((Math.imul(expected, total) | 0) + (((Math.imul(remainder, total) | 0) / (((common / 12) | 0))) | 0)) | 0);
    let rem: number = ((((Math.imul(remainder, total) | 0)) % (((common / 12) | 0))) | 0);
    if ((((Math.imul(2, rem) | 0) > ((common / 12) | 0)) || ((((Math.imul(2, rem) | 0) === ((common / 12) | 0)) && ((((num & 1) | 0)) !== 0))))) {
        (num = ((num + 1) | 0));
    }
    return num;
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
