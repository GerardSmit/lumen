const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let x: Int32Array = new Int32Array([((-19) | 0), 13, 19, 0, ((-19) | 0)]);
    let y: Int32Array = new Int32Array([((-13) | 0), ((-17) | 0), 15, 2, 22]);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let inside: boolean = false;
        for (let edge: number = 0; (edge < 5); (edge = ((edge + 1) | 0))) {
            let next: number = (((((edge + 1) | 0)) % 5) | 0);
            if ((((y[edge] > b)) !== ((y[next] > b)))) {
                let dy: number = ((y[next] - y[edge]) | 0);
                let edgeDistance: number = (((Math.imul((((a - x[edge]) | 0)), dy) | 0) - (Math.imul((((x[next] - x[edge]) | 0)), (((b - y[edge]) | 0))) | 0)) | 0);
                if (((dy > 0) ? (edgeDistance < 0) : (edgeDistance > 0))) {
                    (inside = (!inside));
                }
            }
        }
        if (inside) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), (((c + 33) | 0))) | 0)))));
        }
    }
    return checksum;
}

function main(): void {
    let input: Int32Array = new Int32Array((Math.imul(Records, 6) | 0));
    let state: number = 1987;
    for (let i: number = 0; (i < input.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (input[i] = ((((((state >>> 26) >>> 0)) | 0) - 32) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asIntN(64, (checksum + Run(input))));
    }
    console.log(String(checksum));
    return;
}

main();
