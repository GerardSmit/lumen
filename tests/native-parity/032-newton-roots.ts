let iterations = 0;

function cubeRoot(value: number): number {
    let x = value > 1 ? value / 3 : 1;
    for (;;) {
        const fx = x * x * x - value;
        const dx = fx / (3 * x * x);
        x -= dx;
        iterations++;
        if (Math.abs(dx) < 1e-12 * x) return x;
    }
}

function kepler(meanAnomaly: number, eccentricity: number): number {
    let e = meanAnomaly;
    for (let i = 0; i < 50; i++) {
        const s = e - e * e * e / 6 + e * e * e * e * e / 120;
        const c = 1 - e * e / 2 + e * e * e * e / 24;
        const delta = (e - eccentricity * s - meanAnomaly) / (1 - eccentricity * c);
        e -= delta;
        iterations++;
        if (Math.abs(delta) < 1e-13) break;
    }
    return e;
}

function main(): void {
    let roots = 0;
    for (let i = 1; i <= 400000; i++) roots += cubeRoot(i);
    let anomalies = 0;
    for (let i = 0; i < 400000; i++) anomalies += kepler(i % 1000 / 1000, 0.1 + i % 7 * 0.05);
    console.log(iterations);
    console.log(Math.trunc(roots * 1000));
    console.log(Math.trunc(anomalies * 1000000));
}

main();
