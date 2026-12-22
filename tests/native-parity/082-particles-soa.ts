const Count: number = 8192;

const Steps: number = 1500;

let seed: number = 7;

function NextRandom(): number {
    (seed = ((seed ^ ((seed << 13) >>> 0)) >>> 0));
    (seed = ((seed ^ ((seed >>> 17) >>> 0)) >>> 0));
    (seed = ((seed ^ ((seed << 5) >>> 0)) >>> 0));
    return seed;
}

function Spawn(px: Float32Array, py: Float32Array, vx: Float32Array, vy: Float32Array, life: Int32Array, i: number): void {
    (px[i] = Math.fround(0));
    (py[i] = Math.fround(0));
    (vx[i] = Math.fround((Math.fround((Math.fround(((((((NextRandom() % 2001) >>> 0)) | 0) - 1000) | 0)))) * Math.fround(0.01))));
    (vy[i] = Math.fround((Math.fround((Math.fround(((NextRandom() % 1001) >>> 0)))) * Math.fround(0.03))));
    (life[i] = ((60 + ((((NextRandom() % 240) >>> 0)) | 0)) | 0));
}

function Update(px: Float32Array, py: Float32Array, vx: Float32Array, vy: Float32Array, life: Int32Array, dt: number, gravity: number, drag: number): void {
    for (let i: number = 0; (i < Count); (i = ((i + 1) | 0))) {
        (vy[i] = Math.fround((vy[i] + Math.fround((gravity * dt)))));
        (vx[i] = Math.fround((vx[i] * drag)));
        (vy[i] = Math.fround((vy[i] * drag)));
        (px[i] = Math.fround((px[i] + Math.fround((vx[i] * dt)))));
        (py[i] = Math.fround((py[i] + Math.fround((vy[i] * dt)))));
        (life[i] = ((life[i] - 1) | 0));
    }
}

function main(): void {
    let px: Float32Array = new Float32Array(Count);
    let py: Float32Array = new Float32Array(Count);
    let vx: Float32Array = new Float32Array(Count);
    let vy: Float32Array = new Float32Array(Count);
    let life: Int32Array = new Int32Array(Count);
    for (let i: number = 0; (i < Count); (i = ((i + 1) | 0))) {
        Spawn(px, py, vx, vy, life, i);
    }
    let respawns: bigint = BigInt(0);
    for (let step: number = 0; (step < Steps); (step = ((step + 1) | 0))) {
        Update(px, py, vx, vy, life, Math.fround(0.02), Math.fround((-Math.fround(9.8))), Math.fround(0.995));
        for (let i: number = 0; (i < Count); (i = ((i + 1) | 0))) {
            if (((life[i] <= 0) || (py[i] < Math.fround((-Math.fround(20)))))) {
                Spawn(px, py, vx, vy, life, i);
                (respawns = BigInt.asIntN(64, (respawns + 1n)));
            }
        }
    }
    let sx: number = 0;
    let sy: number = 0;
    let remaining: bigint = BigInt(0);
    for (let i: number = 0; (i < Count); (i = ((i + 1) | 0))) {
        (sx = (sx + px[i]));
        (sy = (sy + py[i]));
        (remaining = BigInt.asIntN(64, (remaining + BigInt(life[i]))));
    }
    console.log(String(respawns));
    console.log(String(remaining));
    console.log(String(BigInt.asIntN(64, BigInt(Math.trunc(((sx * 1000)))))));
    console.log(String(BigInt.asIntN(64, BigInt(Math.trunc(((sy * 1000)))))));
    return;
}

main();
