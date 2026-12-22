function Run(input: Uint8Array): number {
    let minimum: number = input[0];
    let clear: number = ((1 << minimum) | 0);
    let next: number = ((clear + 2) | 0);
    let width: number = ((minimum + 1) | 0);
    let previous: number = ((-1) | 0);
    let prefix: Uint16Array = new Uint16Array(64);
    let suffix: Uint8Array = new Uint8Array(64);
    let reversed: Uint8Array = new Uint8Array(64);
    let hash: number = 0;
    let bit: number = 8;
    while ((((bit + width) | 0) <= (Math.imul(input.length, 8) | 0))) {
        let code: number = 0;
        for (let i: number = 0; (i < width); (i = ((i + 1) | 0)), (bit = ((bit + 1) | 0))) {
            (code = ((code | ((((((((input[((bit / 8) | 0)] >> (((bit & 7) | 0))) | 0)) & 1) | 0)) << i) | 0)) | 0));
        }
        if ((code === clear)) {
            (next = ((clear + 2) | 0));
            (width = ((minimum + 1) | 0));
            (previous = ((-1) | 0));
            continue;
        }
        if ((code === ((clear + 1) | 0))) {
            return hash;
        }
        let used: number = 0;
        let current: number = ((code === next) ? previous : code);
        while ((current >= clear)) {
            (reversed[(used++)] = suffix[current]);
            (current = prefix[current]);
        }
        let head: number = (current & 255);
        (hash = (((Math.imul(hash, 31) >>> 0) + head) >>> 0));
        while ((used > 0)) {
            (hash = (((Math.imul(hash, 31) >>> 0) + reversed[(used = ((used - 1) | 0))]) >>> 0));
        }
        if ((code === next)) {
            (hash = (((Math.imul(hash, 31) >>> 0) + head) >>> 0));
        }
        if ((previous >= 0)) {
            (prefix[next] = (previous & 65535));
            (suffix[(next++)] = head);
            if ((next === ((1 << width) | 0))) {
                (width = ((width + 1) | 0));
            }
        }
        (previous = code);
    }
    return hash;
}

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([2, 68, 92]), new Uint8Array([2, 132, 95]), new Uint8Array([2, 68, 52, 52, 185, 0]), new Uint8Array([2, 220, 102, 135, 5])];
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
