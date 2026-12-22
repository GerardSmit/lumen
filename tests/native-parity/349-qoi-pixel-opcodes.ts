function Run(input: Uint8Array): number {
    let pixels: number = input[0];
    let offset: number = 1;
    let repeat: number = 0;
    let index: Uint32Array = new Uint32Array(64);
    index.fill(0);
    let r: number = 0;
    let g: number = 0;
    let b: number = 0;
    let a: number = 255;
    let hash: number = 0;
    for (let pixel: number = 0; (pixel < pixels); (pixel = ((pixel + 1) | 0))) {
        if ((repeat > 0)) {
            (repeat = ((repeat - 1) | 0));
        }
        else {
            let opcode: number = input[(offset++)];
            if (((value1: number) => ((value1 === 254) || (value1 === 255)))(opcode)) {
                (r = input[(offset++)]);
                (g = input[(offset++)]);
                (b = input[(offset++)]);
                if ((opcode === 255)) {
                    (a = input[(offset++)]);
                }
            }
            else {
                switch (((opcode >> 6) | 0)) {
                    case 0:
                    {
                        let color: number = index[opcode];
                        (r = (color & 255));
                        (g = ((((color >>> 8) >>> 0)) & 255));
                        (b = ((((color >>> 16) >>> 0)) & 255));
                        (a = ((((color >>> 24) >>> 0)) & 255));
                        break;
                    }
                    case 1:
                    {
                        (r = (((((((r + ((((((opcode >> 4) | 0)) & 3) | 0))) | 0) - 2) | 0)) & 255) | 0));
                        (g = (((((((g + ((((((opcode >> 2) | 0)) & 3) | 0))) | 0) - 2) | 0)) & 255) | 0));
                        (b = (((((((b + (((opcode & 3) | 0))) | 0) - 2) | 0)) & 255) | 0));
                        break;
                    }
                    case 2:
                    {
                        let second: number = input[(offset++)];
                        let dg: number = (((((opcode & 63) | 0)) - 32) | 0);
                        (r = (((((((((r + dg) | 0) + (((second >> 4) | 0))) | 0) - 8) | 0)) & 255) | 0));
                        (g = (((((g + dg) | 0)) & 255) | 0));
                        (b = (((((((((b + dg) | 0) + (((second & 15) | 0))) | 0) - 8) | 0)) & 255) | 0));
                        break;
                    }
                    case 3:
                    {
                        (repeat = ((opcode & 63) | 0));
                        break;
                    }
                }
            }
        }
        let packed: number = (((((((r >>> 0) | ((((g >>> 0) << 8) >>> 0))) >>> 0) | ((((b >>> 0) << 16) >>> 0))) >>> 0) | ((((a >>> 0) << 24) >>> 0))) >>> 0);
        (index[((((((((((Math.imul(r, 3) | 0) + (Math.imul(g, 5) | 0)) | 0) + (Math.imul(b, 7) | 0)) | 0) + (Math.imul(a, 11) | 0)) | 0)) & 63) | 0)] = packed);
        (hash = (((Math.imul(hash, 31) >>> 0) + packed) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (Uint8Array)[] = [new Uint8Array([8, 254, 1, 2, 3, 254, 34, 11, 8, 23, 127, 195]), new Uint8Array([5, 106, 166, 88, 255, 1, 3, 4, 120, 193]), new Uint8Array([4, 255, 31, 17, 5, 0, 254, 20, 19, 10, 193]), new Uint8Array([7, 198])];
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
