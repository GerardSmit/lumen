function Run(input: Uint8Array): number {
    let count: number = input[0];
    let updates: number = input[1];
    let dense: Uint8Array = input.subarray(2, (2 + count)).slice();
    let patch: Uint8Array = input.subarray((((2 + count) | 0)));
    for (let i: number = 0; (i < updates); (i = ((i + 1) | 0))) {
        (dense[patch[(Math.imul(i, 2) | 0)]] = patch[(((Math.imul(i, 2) | 0) + 1) | 0)]);
    }
    let hash: number = 0;
    for (const unit of dense) {
        (hash = (((Math.imul(hash, 31) >>> 0) + unit) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([7, 3, 10, 30, 20, 60, 40, 50, 80, 0, 92, 3, 12, 6, 111]), new Uint8Array([4, 1, 16, 32, 64, 128, 2, 15]), new Uint8Array([3, 0, 1, 2, 3]), new Uint8Array([8, 3, 0, 1, 2, 3, 4, 5, 6, 7, 1, 9, 2, 11, 7, 8])];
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
