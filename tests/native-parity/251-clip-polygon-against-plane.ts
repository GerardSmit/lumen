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
        let f: number = input[((offset + 5) | 0)];
        let x: Int32Array = new Int32Array([a, c, e]);
        let y: Int32Array = new Int32Array([b, d, f]);
        let insideVertices: number = 0;
        let boundaryMoment: number = 0;
        for (let k: number = 0; (k < 3); (k = ((k + 1) | 0))) {
            let next: number = (((((k + 1) | 0)) % 3) | 0);
            let edgeStart: number = ((((x[k] + y[k]) | 0) - 4) | 0);
            let edgeEnd: number = ((((x[next] + y[next]) | 0) - 4) | 0);
            if ((edgeStart >= 0)) {
                (insideVertices = ((insideVertices + 1) | 0));
                (boundaryMoment = ((boundaryMoment + (Math.imul(16, x[k]) | 0)) | 0));
            }
            if ((((edgeStart >= 0)) !== ((edgeEnd >= 0)))) {
                (insideVertices = ((insideVertices + 1) | 0));
                (boundaryMoment = ((boundaryMoment + (((Math.imul(16, x[k]) | 0) + (((Math.imul((Math.imul(16, (((x[next] - x[k]) | 0))) | 0), edgeStart) | 0) / (((edgeStart - edgeEnd) | 0))) | 0)) | 0)) | 0));
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((((Math.imul(31, insideVertices) | 0) + boundaryMoment) | 0)))));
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
