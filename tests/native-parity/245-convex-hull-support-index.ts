const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let d: number = input[((offset + 3) | 0)];
        let e: number = input[((offset + 4) | 0)];
        let directionX: number = a;
        let directionY: number = b;
        let best: number = ((-99999) | 0);
        let selected: number = 0;
        for (let vertex: number = 0; (vertex < 8); (vertex = ((vertex + 1) | 0))) {
            let x: number = ((((((((((Math.imul(vertex, vertex) | 0) + (Math.imul((((c & 7) | 0)), vertex) | 0)) | 0) + 13) | 0)) % 29) | 0) - 14) | 0);
            let y: number = ((((((((Math.imul((Math.imul(vertex, vertex) | 0), vertex) | 0) + (Math.imul((((d & 15) | 0)), vertex) | 0)) | 0)) % 37) | 0) - 18) | 0);
            let projection: number = (((Math.imul(x, directionX) | 0) + (Math.imul(y, directionY) | 0)) | 0);
            if ((projection > best)) {
                (best = projection);
                (selected = vertex);
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((((Math.imul(5, best) | 0) + (Math.imul((((selected + 1) | 0)), (((e + 33) | 0))) | 0)) | 0)))));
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
