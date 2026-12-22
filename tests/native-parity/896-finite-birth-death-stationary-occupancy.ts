const Width: number = 8;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 5, 4, 3, 2, 1, 1, 1, 1, 3, 4, 5, 3, 5, 1, 3, 4, 4, 5, 2, 2, 5, 2, 2, 2, 2, 3, 1, 3, 4, 1, 1, 2, 3, 4, 1, 4, 4, 2, 3, 4, 2, 4, 5, 1, 4, 5, 2, 1, 5, 5, 1, 1, 3, 1, 2, 5, 3, 4, 1, 5, 2, 2, 2, 2, 1, 5, 1, 5, 2, 4, 4, 2, 2, 1, 4, 5, 4, 1, 2, 5, 2, 3, 3, 3, 1, 1, 4, 1, 4, 1, 2, 4, 3, 3, 3, 2, 3, 2, 4, 3, 1, 4, 4, 5, 5, 2, 3, 2, 2, 2, 1, 5, 2, 1, 1, 3, 4, 1, 3, 3, 3, 2, 2, 1, 2, 5, 5, 4, 4, 4, 4, 4, 1, 2, 4, 4, 5, 5, 4, 2, 1, 4, 2, 4, 3, 3, 5, 1, 3, 1, 5, 1, 3, 1, 2, 3, 1, 3, 2, 1, 1, 4, 2, 5, 5, 1, 5, 4, 3, 4, 5, 1, 1, 1, 5, 1, 1, 5, 3, 3, 5, 5, 2, 2, 5, 2, 2, 4, 4, 4, 3, 4, 2, 3, 2, 1, 3, 5, 1, 2, 2, 1, 4, 3, 2, 1, 2, 3, 5, 5, 4, 5, 4, 5, 4, 5, 4, 5, 5, 3, 2, 3, 5, 2, 4, 4, 2, 5, 3, 3, 2, 2, 1, 2, 5, 3, 5, 4, 3, 5, 3, 2, 3, 5, 3, 3, 2, 5, 1, 3, 3, 1, 3, 5, 2, 4, 2, 3, 5, 4, 5, 2, 5, 5, 4, 2, 5, 5, 4, 4, 2, 3, 4, 4, 5, 2, 4, 2, 5, 5, 4, 3, 2, 4, 2, 4, 3, 3, 1, 1, 5, 3, 2, 5, 1, 1, 3, 3, 2, 4, 4, 5, 3, 1, 1, 3, 2, 1, 5, 3, 5, 2, 3, 5, 4, 1, 5, 4, 2, 2, 3, 3, 3, 4, 4, 5, 5, 5, 1, 5, 3, 3, 4, 2, 3, 5, 1, 3, 2, 5, 3, 4, 4, 2, 2, 4, 4, 2, 1, 3, 4, 5, 5, 2, 5, 5, 2, 5, 2, 5, 5, 2, 4, 3, 5, 5, 1, 1, 2, 1, 5, 4, 4, 4, 3, 2, 1, 5, 1, 5, 4, 5, 5, 4, 4, 2, 2, 2, 2, 1, 4, 1, 5, 4, 1, 1, 3, 2, 3, 1, 3, 2, 3, 4, 1, 1, 3, 1, 2, 5, 4, 5, 4, 1, 4, 5, 4, 1, 5, 2, 4, 3, 3, 2, 3, 3, 1, 4, 2, 2, 1, 2, 2, 5, 3, 1, 2, 1, 4, 3, 1, 1, 1, 2, 4, 3, 5, 2]);

const Expected: Int32Array = new Int32Array([200, 83, 342, 267, 241, 251, 170, 212, 213, 251, 141, 212, 301, 149, 178, 254, 114, 107, 262, 258, 254, 222, 160, 277, 153, 146, 167, 242, 208, 263, 270, 82, 200, 101, 172, 241, 208, 195, 227, 198, 65, 208, 123, 169, 121, 208, 231, 293, 135, 71, 246, 195, 322, 255, 161, 267, 227, 39]);

function Solve(x: Int32Array): number {
    let num: number = 0;
    let den: number = 0;
    let product: number = 1;
    for (let i: number = 4; (i < 8); (i = ((i + 1) | 0))) {
        (product = (Math.imul(product, x[i]) | 0));
    }
    for (let state: number = 0; (state <= 4); (state = ((state + 1) | 0))) {
        (den = ((den + product) | 0));
        (num = ((num + (Math.imul(state, product) | 0)) | 0));
        if ((state < 4)) {
            (product = (Math.imul(((product / x[((4 + state) | 0)]) | 0), x[state]) | 0));
        }
    }
    return ((((Math.imul(100, num) | 0)) / den) | 0);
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
