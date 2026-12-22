const Width: number = 256;

const Height: number = 192;

const Generations: number = 200;

let seed: number = 20240601;

function NextRandom(): number {
    (seed = ((seed ^ ((seed << 13) >>> 0)) >>> 0));
    (seed = ((seed ^ ((seed >>> 17) >>> 0)) >>> 0));
    (seed = ((seed ^ ((seed << 5) >>> 0)) >>> 0));
    return seed;
}

function Population(grid: Uint8Array): number {
    let alive: number = 0;
    for (const cell of grid) {
        (alive = ((alive + cell) | 0));
    }
    return alive;
}

function Step(grid: Uint8Array, next: Uint8Array): void {
    for (let y: number = 0; (y < Height); (y = ((y + 1) | 0))) {
        let up: number = (Math.imul((((((((y + Height) | 0) - 1) | 0)) % Height) | 0), Width) | 0);
        let row: number = (Math.imul(y, Width) | 0);
        let down: number = (Math.imul((((((y + 1) | 0)) % Height) | 0), Width) | 0);
        for (let x: number = 0; (x < Width); (x = ((x + 1) | 0))) {
            let left: number = (((((((x + Width) | 0) - 1) | 0)) % Width) | 0);
            let right: number = (((((x + 1) | 0)) % Width) | 0);
            let n: number = ((((((((((((((grid[((up + left) | 0)] + grid[((up + x) | 0)]) | 0) + grid[((up + right) | 0)]) | 0) + grid[((row + left) | 0)]) | 0) + grid[((row + right) | 0)]) | 0) + grid[((down + left) | 0)]) | 0) + grid[((down + x) | 0)]) | 0) + grid[((down + right) | 0)]) | 0);
            (next[((row + x) | 0)] = (((((n === 3) || (((n === 2) && (grid[((row + x) | 0)] !== 0)))) ? 1 : 0)) & 255));
        }
    }
}

function main(): void {
    let grid: Uint8Array = new Uint8Array((Math.imul(Width, Height) | 0));
    let next: Uint8Array = new Uint8Array((Math.imul(Width, Height) | 0));
    for (let i: number = 0; (i < grid.length); (i = ((i + 1) | 0))) {
        (grid[i] = ((((((NextRandom() % 100) >>> 0) < 35) ? 1 : 0)) & 255));
    }
    let history: bigint = BigInt(0);
    let peak: number = 0;
    for (let g: number = 0; (g < Generations); (g = ((g + 1) | 0))) {
        Step(grid, next);
        ([grid, next] = ([next, grid]).cloneValue());
        let alive: number = Population(grid);
        (history = BigInt.asIntN(64, (history + BigInt(alive))));
        (peak = (Math.max(peak, alive) | 0));
    }
    let hash: number = 2166136261;
    for (const cell of grid) {
        (hash = (Math.imul((((hash ^ cell) >>> 0)), 16777619) >>> 0));
    }
    console.log(String(Population(grid)));
    console.log(String(history));
    console.log(String(peak));
    console.log(String(hash));
    return;
}

main();
