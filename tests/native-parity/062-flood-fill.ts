const width = 1500;
const height = 1200;
const cells = width * height;
let state = 0x9E3779B97F4A7C15n;

function nextRandom(): number {
    state ^= state >> 12n;
    state = BigInt.asUintN(64, state ^ (state << 25n));
    state ^= state >> 27n;
    return Number(BigInt.asUintN(64, state * 2685821657736338717n) >> 32n);
}

function fill(open: Uint8Array, label: Int32Array, stack: Int32Array, start: number, id: number): number {
    let top = 0;
    let size = 0;
    stack[top++] = start;
    label[start] = id;
    while (top > 0) {
        const cell = stack[--top];
        size++;
        const x = cell % width;
        if (x > 0 && open[cell - 1] && label[cell - 1] === 0) {
            label[cell - 1] = id;
            stack[top++] = cell - 1;
        }
        if (x < width - 1 && open[cell + 1] && label[cell + 1] === 0) {
            label[cell + 1] = id;
            stack[top++] = cell + 1;
        }
        if (cell >= width && open[cell - width] && label[cell - width] === 0) {
            label[cell - width] = id;
            stack[top++] = cell - width;
        }
        if (cell < cells - width && open[cell + width] && label[cell + width] === 0) {
            label[cell + width] = id;
            stack[top++] = cell + width;
        }
    }
    return size;
}

function main(): void {
    const open = new Uint8Array(cells);
    const label = new Int32Array(cells);
    const stack = new Int32Array(cells);
    for (let i = 0; i < cells; i++) open[i] = nextRandom() % 1000 < 580 ? 1 : 0;
    let regions = 0;
    let largest = 0;
    let singles = 0;
    let weighted = 0;
    for (let i = 0; i < cells; i++) {
        if (!open[i] || label[i] !== 0) continue;
        const size = fill(open, label, stack, i, ++regions);
        largest = Math.max(largest, size);
        if (size === 1) singles++;
        weighted += size * size;
    }
    let checksum = 0;
    for (let i = 0; i < cells; i += 7) checksum += label[i];
    console.log(regions);
    console.log(largest);
    console.log(singles);
    console.log(weighted);
    console.log(checksum);
}

main();
