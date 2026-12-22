const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let position: number = 0;
    let waypoint: number = 0;
    let route: Int32Array = new Int32Array([7, 81, ((-12) | 0), ((-97) | 0), 30, 121]);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let target: number = route[waypoint];
        let remaining: number = ((target - position) | 0);
        let step: number = (Math.min((Math.abs(remaining) | 0), ((2 + (((a & 7) | 0))) | 0)) | 0);
        (position = ((position + ((remaining < 0) ? ((-step) | 0) : step)) | 0));
        if ((position === target)) {
            (waypoint = (((((waypoint + 1) | 0)) % 6) | 0));
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((((Math.imul(position, 5) | 0) + waypoint) | 0)))));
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
