const size = 400;
const maxIter = 200;

function escapeTime(cr: number, ci: number): number {
    let zr = 0;
    let zi = 0;
    let n = 0;
    while (n < maxIter && zr * zr + zi * zi <= 4) {
        const t = zr * zr - zi * zi + cr;
        zi = 2 * zr * zi + ci;
        zr = t;
        n++;
    }
    return n;
}

function main(): void {
    let total = 0;
    let inside = 0;
    let edge = 0;
    for (let y = 0; y < size; y++) {
        const ci = -1.5 + 3 * y / size;
        for (let x = 0; x < size; x++) {
            const cr = -2 + 3 * x / size;
            const n = escapeTime(cr, ci);
            total += n;
            if (n === maxIter) inside++;
            else edge += Math.sqrt(cr * cr + ci * ci) / (n + 1);
        }
    }
    console.log(total);
    console.log(inside);
    console.log(Math.trunc(edge * 1000));
}

main();
