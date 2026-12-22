interface Particle {
    x: number;
    y: number;
    vx: number;
    vy: number;
    bounces: number;
}

const count = 1000;
const steps = 20000;
const width = 100000;
const height = 60000;
let seed = 12345;

function nextRandom(range: number): number {
    seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
    return (seed >>> 8) % range;
}

function step(p: Particle): void {
    p.x += p.vx;
    p.y += p.vy;
    if (p.x < 0 || p.x >= width) {
        p.vx = -p.vx;
        p.x += 2 * p.vx;
        p.bounces++;
    }
    if (p.y < 0 || p.y >= height) {
        p.vy = -p.vy;
        p.y += 2 * p.vy;
        p.bounces++;
    }
}

function main(): void {
    const particles: Particle[] = [];
    for (let i = 0; i < count; i++) {
        particles.push({
            x: nextRandom(width),
            y: nextRandom(height),
            vx: nextRandom(401) - 200,
            vy: nextRandom(401) - 200,
            bounces: 0,
        });
    }
    for (let s = 0; s < steps; s++) {
        for (let i = 0; i < count; i++) step(particles[i]);
    }
    let sx = 0;
    let sy = 0;
    let bounces = 0;
    for (let i = 0; i < count; i++) {
        sx += particles[i].x;
        sy += particles[i].y;
        bounces += particles[i].bounces;
    }
    console.log(sx);
    console.log(sy);
    console.log(bounces);
}

main();
