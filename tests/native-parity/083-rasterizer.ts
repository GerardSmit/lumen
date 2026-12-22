class Point {
    X: number = 0;

    Y: number = 0;

    constructor(x: number = 0, y: number = 0) {
        (this.X = x);
        (this.Y = y);
    }

    cloneValue(): Point { return Object.assign(Object.create(Point.prototype) as Point, { X: this.X, Y: this.Y }); }
}

const Width: number = 320;

const Height: number = 240;

const Triangles: number = 3000;

const Frames: number = 6;

let seed: number = 99;

function NextRandom(range: number): number {
    (seed = (((Math.imul(seed, 1103515245) >>> 0) + 12345) >>> 0));
    return (((((((seed >>> 8) >>> 0)) % (range >>> 0)) >>> 0)) | 0);
}

function Edge(a: Point, b: Point, px: number, py: number): number {
    return (((Math.imul((((b.X - a.X) | 0)), (((py - a.Y) | 0))) | 0) - (Math.imul((((b.Y - a.Y) | 0)), (((px - a.X) | 0))) | 0)) | 0);
}

function DrawTriangle(color: Uint32Array, depth: Int32Array, p0: Point, p1: Point, p2: Point, z: number, c: number): bigint {
    let area: number = Edge((p0).cloneValue(), (p1).cloneValue(), p2.X, p2.Y);
    if ((area === 0)) {
        return BigInt(0);
    }
    if ((area < 0)) {
        ([(p1).cloneValue(), (p2).cloneValue()] = ([(p2).cloneValue(), (p1).cloneValue()]).cloneValue());
    }
    let minX: number = (Math.max((Math.min(p0.X, (Math.min(p1.X, p2.X) | 0)) | 0), 0) | 0);
    let maxX: number = (Math.min((Math.max(p0.X, (Math.max(p1.X, p2.X) | 0)) | 0), ((Width - 1) | 0)) | 0);
    let minY: number = (Math.max((Math.min(p0.Y, (Math.min(p1.Y, p2.Y) | 0)) | 0), 0) | 0);
    let maxY: number = (Math.min((Math.max(p0.Y, (Math.max(p1.Y, p2.Y) | 0)) | 0), ((Height - 1) | 0)) | 0);
    let written: bigint = BigInt(0);
    for (let y: number = minY; (y <= maxY); (y = ((y + 1) | 0))) {
        for (let x: number = minX; (x <= maxX); (x = ((x + 1) | 0))) {
            let w0: number = Edge((p1).cloneValue(), (p2).cloneValue(), x, y);
            let w1: number = Edge((p2).cloneValue(), (p0).cloneValue(), x, y);
            let w2: number = Edge((p0).cloneValue(), (p1).cloneValue(), x, y);
            if (((((((w0 | w1) | 0) | w2) | 0)) >= 0)) {
                let index: number = (((Math.imul(y, Width) | 0) + x) | 0);
                if ((z < depth[index])) {
                    (depth[index] = z);
                    (color[index] = c);
                    (written = BigInt.asIntN(64, (written + 1n)));
                }
            }
        }
    }
    return written;
}

function RandomVertex(cx: number, cy: number): Point {
    return new Point(((((cx + NextRandom(61)) | 0) - 30) | 0), ((((cy + NextRandom(61)) | 0) - 30) | 0));
}

function main(): void {
    let color: Uint32Array = new Uint32Array((Math.imul(Width, Height) | 0));
    let depth: Int32Array = new Int32Array((Math.imul(Width, Height) | 0));
    let written: bigint = BigInt(0);
    let hash: number = 2166136261;
    for (let frame: number = 0; (frame < Frames); (frame = ((frame + 1) | 0))) {
        for (let i: number = 0; (i < color.length); (i = ((i + 1) | 0))) {
            (color[i] = 0);
            (depth[i] = 2147483647);
        }
        for (let t: number = 0; (t < Triangles); (t = ((t + 1) | 0))) {
            let cx: number = ((NextRandom(((Width + 40) | 0)) - 20) | 0);
            let cy: number = ((NextRandom(((Height + 40) | 0)) - 20) | 0);
            let p0: Point = (RandomVertex(cx, cy)).cloneValue();
            let p1: Point = (RandomVertex(cx, cy)).cloneValue();
            let p2: Point = (RandomVertex(cx, cy)).cloneValue();
            let z: number = NextRandom(100000);
            let c: number = (((NextRandom(16777215) >>> 0) | 4278190080) >>> 0);
            (written = BigInt.asIntN(64, (written + DrawTriangle(color, depth, (p0).cloneValue(), (p1).cloneValue(), (p2).cloneValue(), z, c))));
        }
        for (const pixel of color) {
            (hash = ((hash ^ pixel) >>> 0));
            (hash = (Math.imul(hash, 16777619) >>> 0));
        }
    }
    let covered: number = 0;
    for (const pixel of color) {
        if ((pixel !== 0)) {
            (covered = ((covered + 1) | 0));
        }
    }
    console.log(String(written));
    console.log(String(covered));
    console.log(String(hash));
    return;
}

main();
