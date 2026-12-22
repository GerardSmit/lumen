const CellsX: number = 400;

const CellsY: number = 300;

const Width: number = (((Math.imul(2, CellsX) | 0) + 1) | 0);

const Height: number = (((Math.imul(2, CellsY) | 0) + 1) | 0);

const Size: number = (Math.imul(Width, Height) | 0);

const Mazes: number = 4;

let seed: number = 314159;

function NextRandom(): number {
    (seed = (((Math.imul(seed, 1664525) >>> 0) + 1013904223) >>> 0));
    return ((seed >>> 16) >>> 0);
}

function Carve(wall: (boolean)[], stack: Int32Array): void {
    let options: Int32Array = new Int32Array(4);
    for (let i: number = 0; (i < wall.length); (i = ((i + 1) | 0))) {
        (wall[i] = true);
    }
    let start: number = ((Width + 1) | 0);
    (wall[start] = false);
    let top: number = 0;
    (stack[(top++)] = start);
    while ((top > 0)) {
        let cell: number = stack[((top - 1) | 0)];
        let x: number = ((cell % Width) | 0);
        let y: number = ((cell / Width) | 0);
        let count: number = 0;
        if (((((x + 2) | 0) < Width) && wall[((cell + 2) | 0)])) {
            (options[(count++)] = 2);
        }
        if (((((x - 2) | 0) > 0) && wall[((cell - 2) | 0)])) {
            (options[(count++)] = ((-2) | 0));
        }
        if (((((y + 2) | 0) < Height) && wall[((cell + (Math.imul(2, Width) | 0)) | 0)])) {
            (options[(count++)] = (Math.imul(2, Width) | 0));
        }
        if (((((y - 2) | 0) > 0) && wall[((cell - (Math.imul(2, Width) | 0)) | 0)])) {
            (options[(count++)] = (Math.imul(((-2) | 0), Width) | 0));
        }
        if ((count === 0)) {
            (top = ((top - 1) | 0));
            continue;
        }
        let d: number = options[((((NextRandom() % (count >>> 0)) >>> 0)) | 0)];
        (wall[((cell + ((d / 2) | 0)) | 0)] = false);
        (wall[((cell + d) | 0)] = false);
        (stack[(top++)] = ((cell + d) | 0));
    }
}

function Solve(wall: (boolean)[], dist: Int32Array, queue: Int32Array, start: number, goal: number): number {
    let around: Int32Array = new Int32Array(4);
    for (let i: number = 0; (i < dist.length); (i = ((i + 1) | 0))) {
        (dist[i] = ((-1) | 0));
    }
    let head: number = 0;
    let tail: number = 0;
    (dist[start] = 0);
    (queue[(tail++)] = start);
    while ((head < tail)) {
        let cell: number = queue[(head++)];
        if ((cell === goal)) {
            break;
        }
        let d: number = ((dist[cell] + 1) | 0);
        (around[0] = ((cell + 1) | 0));
        (around[1] = ((cell - 1) | 0));
        (around[2] = ((cell + Width) | 0));
        (around[3] = ((cell - Width) | 0));
        for (const n of around) {
            if (((!wall[n]) && (dist[n] < 0))) {
                (dist[n] = d);
                (queue[(tail++)] = n);
            }
        }
    }
    return dist[goal];
}

function DeadEnds(wall: (boolean)[]): number {
    let count: number = 0;
    for (let y: number = 1; (y < Height); (y = ((y + 2) | 0))) {
        for (let x: number = 1; (x < Width); (x = ((x + 2) | 0))) {
            let cell: number = (((Math.imul(y, Width) | 0) + x) | 0);
            let exits: number = 0;
            if ((!wall[((cell + 1) | 0)])) {
                (exits = ((exits + 1) | 0));
            }
            if ((!wall[((cell - 1) | 0)])) {
                (exits = ((exits + 1) | 0));
            }
            if ((!wall[((cell + Width) | 0)])) {
                (exits = ((exits + 1) | 0));
            }
            if ((!wall[((cell - Width) | 0)])) {
                (exits = ((exits + 1) | 0));
            }
            if ((exits === 1)) {
                (count = ((count + 1) | 0));
            }
        }
    }
    return count;
}

function main(): void {
    let wall: (boolean)[] = new Array<boolean>(Size).fill(false);
    let dist: Int32Array = new Int32Array(Size);
    let queue: Int32Array = new Int32Array(Size);
    let pathTotal: bigint = BigInt(0);
    let longest: number = 0;
    let ends: number = 0;
    for (let m: number = 0; (m < Mazes); (m = ((m + 1) | 0))) {
        Carve(wall, queue);
        (ends = ((ends + DeadEnds(wall)) | 0));
        let path: number = Solve(wall, dist, queue, ((Width + 1) | 0), ((((Size - Width) | 0) - 2) | 0));
        (pathTotal = BigInt.asIntN(64, (pathTotal + BigInt(path))));
        (longest = (Math.max(longest, path) | 0));
    }
    console.log(String(pathTotal));
    console.log(String(longest));
    console.log(String(ends));
    return;
}

main();
