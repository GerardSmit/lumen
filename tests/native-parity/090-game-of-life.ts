const Size: number = 256;

const Stride: number = ((Size + 2) | 0);

const Generations: number = 250;

function Step(from: Uint8Array, to: Uint8Array): number {
    let population: number = 0;
    for (let y: number = 1; (y <= Size); (y = ((y + 1) | 0))) {
        for (let x: number = 1; (x <= Size); (x = ((x + 1) | 0))) {
            let i: number = (((Math.imul(y, Stride) | 0) + x) | 0);
            let neighbours: number = ((((((((((((((from[((((i - Stride) | 0) - 1) | 0)] + from[((i - Stride) | 0)]) | 0) + from[((((i - Stride) | 0) + 1) | 0)]) | 0) + from[((i - 1) | 0)]) | 0) + from[((i + 1) | 0)]) | 0) + from[((((i + Stride) | 0) - 1) | 0)]) | 0) + from[((i + Stride) | 0)]) | 0) + from[((((i + Stride) | 0) + 1) | 0)]) | 0);
            let alive: boolean = ((neighbours === 3) || (((neighbours === 2) && (from[i] !== 0))));
            (to[i] = (alive ? (1 & 255) : (0 & 255)));
            if (alive) {
                (population = ((population + 1) | 0));
            }
        }
    }
    return population;
}

function main(): void {
    let current: Uint8Array = new Uint8Array((Math.imul(Stride, Stride) | 0));
    let next: Uint8Array = new Uint8Array((Math.imul(Stride, Stride) | 0));
    let seed: number = 4242;
    for (let y: number = 1; (y <= Size); (y = ((y + 1) | 0))) {
        for (let x: number = 1; (x <= Size); (x = ((x + 1) | 0))) {
            (seed = (((Math.imul(seed, 1103515245) >>> 0) + 12345) >>> 0));
            (current[(((Math.imul(y, Stride) | 0) + x) | 0)] = (((((((seed >>> 16) >>> 0)) % 3) >>> 0) === 0) ? (1 & 255) : (0 & 255)));
        }
    }
    let history: bigint = BigInt(0);
    let population: number = 0;
    for (let g: number = 0; (g < Generations); (g = ((g + 1) | 0))) {
        (population = Step(current, next));
        (history = BigInt.asIntN(64, (history + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(population)) * BigInt((BigInt(((g + 1) | 0)))))))));
        ([current, next] = ([next, current]).cloneValue());
    }
    let hash: number = 2166136261;
    for (const cell of current) {
        (hash = (Math.imul((((hash ^ cell) >>> 0)), 16777619) >>> 0));
    }
    console.log(String(population));
    console.log(String(history));
    console.log(String(hash));
    return;
}

main();
