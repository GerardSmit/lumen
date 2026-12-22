interface Body {
    x: number;
    y: number;
    z: number;
    vx: number;
    vy: number;
    vz: number;
    mass: number;
}

const steps = 1500;
const dt = 0.001;
const softening = 0.01;

function advance(bodies: Body[], time: number): void {
    for (const body of bodies) {
        let ax = 0;
        let ay = 0;
        let az = 0;
        for (const other of bodies) {
            const dx = other.x - body.x;
            const dy = other.y - body.y;
            const dz = other.z - body.z;
            const d2 = dx * dx + dy * dy + dz * dz + softening;
            const inv = 1 / (d2 * Math.sqrt(d2));
            ax += other.mass * dx * inv;
            ay += other.mass * dy * inv;
            az += other.mass * dz * inv;
        }
        body.vx += ax * time;
        body.vy += ay * time;
        body.vz += az * time;
    }
    for (const body of bodies) {
        body.x += body.vx * time;
        body.y += body.vy * time;
        body.z += body.vz * time;
    }
}

function kineticEnergy(bodies: Body[]): number {
    let energy = 0;
    for (const b of bodies) energy += 0.5 * b.mass * (b.vx * b.vx + b.vy * b.vy + b.vz * b.vz);
    return energy;
}

let seed = 99;
function position(): number {
    seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
    return (seed >>> 8) % 2000 / 1000 - 1;
}

function main(): void {
    const bodies: Body[] = [];
    for (let i = 0; i < 96; i++) {
        const x = position();
        const y = position();
        const z = position();
        bodies.push({x, y, z, vx: -y * 0.5, vy: x * 0.5, vz: 0, mass: 0.5 + i % 5 * 0.25});
    }
    let trace = 0;
    for (let s = 0; s < steps; s++) {
        advance(bodies, dt);
        if (s % 100 === 0) trace += Math.trunc(kineticEnergy(bodies) * 1000000);
    }
    let cx = 0;
    let cy = 0;
    let cz = 0;
    for (const b of bodies) {
        cx += b.x * b.mass;
        cy += b.y * b.mass;
        cz += b.z * b.mass;
    }
    console.log(trace);
    console.log(Math.trunc(kineticEnergy(bodies) * 1000000000));
    console.log(Math.trunc(cx * 1000000000));
    console.log(Math.trunc(cy * 1000000000));
    console.log(Math.trunc(cz * 1000000000));
}

main();
