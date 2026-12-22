function Run(input: Uint8Array): number {
    let source: number = input[0];
    let target: number = input[1];
    let before: number = input[2];
    let after: number = input[3];
    let sourceMiddle: number = ((((source - before) | 0) - after) | 0);
    let targetMiddle: number = ((((target - before) | 0) - after) | 0);
    let hash: number = 0;
    for (let position: number = 0; (position < target); (position = ((position + 1) | 0))) {
        let sample: number = ((position < before) ? position : ((position >= ((target - after) | 0)) ? ((position - (((target - source) | 0))) | 0) : ((before + (((Math.imul((((position - before) | 0)), sourceMiddle) | 0) / targetMiddle) | 0)) | 0)));
        (hash = (((Math.imul(hash, 31) >>> 0) + (sample >>> 0)) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([7, 13, 2, 1]), new Uint8Array([9, 21, 3, 2]), new Uint8Array([5, 5, 1, 2]), new Uint8Array([11, 27, 0, 1])];
    let checksum: number = 2166136261;
    for (let rep: number = 0; (rep < 2048); (rep = ((rep + 1) | 0))) {
        for (let i: number = 0; (i < fixtures.length); (i = ((i + 1) | 0))) {
            let input: Uint8Array = fixtures[(((((i + rep) | 0)) % fixtures.length) | 0)];
            (checksum = (Math.imul((((checksum ^ Run(input)) >>> 0)), 16777619) >>> 0));
        }
    }
    console.log(String(checksum));
    return;
}

main();
