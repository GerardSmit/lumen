const width = 1000;
const height = 1000;
const cells = width * height;
let seed = 2463534242;

function nextRandom(): number {
    seed ^= seed << 13;
    seed ^= seed >>> 17;
    seed ^= seed << 5;
    return seed >>> 0;
}

function bfs(wall: Uint8Array, distances: Int32Array, queue: Int32Array, start: number): [number, number, number] {
    for (let i = 0; i < distances.length; i++) distances[i] = -1;
    let head = 0;
    let tail = 0;
    distances[start] = 0;
    queue[tail++] = start;
    while (head < tail) {
        const cell = queue[head++];
        const x = cell % width;
        const y = Math.trunc(cell / width);
        const distance = distances[cell] + 1;
        if (x > 0 && !wall[cell - 1] && distances[cell - 1] < 0) {
            distances[cell - 1] = distance;
            queue[tail++] = cell - 1;
        }
        if (x < width - 1 && !wall[cell + 1] && distances[cell + 1] < 0) {
            distances[cell + 1] = distance;
            queue[tail++] = cell + 1;
        }
        if (y > 0 && !wall[cell - width] && distances[cell - width] < 0) {
            distances[cell - width] = distance;
            queue[tail++] = cell - width;
        }
        if (y < height - 1 && !wall[cell + width] && distances[cell + width] < 0) {
            distances[cell + width] = distance;
            queue[tail++] = cell + width;
        }
    }
    let sum = 0;
    let farthest = 0;
    for (let i = 0; i < tail; i++) {
        const distance = distances[queue[i]];
        sum += distance;
        farthest = Math.max(farthest, distance);
    }
    return [tail, sum, farthest];
}

function main(): void {
    const wall = new Uint8Array(cells);
    const distances = new Int32Array(cells);
    const queue = new Int32Array(cells);
    for (let i = 0; i < cells; i++) wall[i] = nextRandom() % 100 < 30 ? 1 : 0;
    let distanceSum = 0;
    let farthest = 0;
    let reached = 0;
    for (let r = 0; r < 6; r++) {
        const start = nextRandom() % cells;
        wall[start] = 0;
        const [count, sum, far] = bfs(wall, distances, queue, start);
        reached += count;
        distanceSum += sum;
        farthest = Math.max(farthest, far);
    }
    console.log(reached);
    console.log(distanceSum);
    console.log(farthest);
}

main();
