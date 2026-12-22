const width = 192;
const height = 160;
const steps = 600;

function step(src: Float64Array, dst: Float64Array, alpha: number): void {
    for (let y = 1; y < height - 1; y++) {
        for (let x = 1; x < width - 1; x++) {
            const i = y * width + x;
            const lap = src[i - 1] + src[i + 1] + src[i - width] + src[i + width] - 4 * src[i];
            dst[i] = src[i] + alpha * lap;
        }
    }
}

function main(): void {
    let a = new Float64Array(width * height);
    let b = new Float64Array(width * height);
    for (let x = 0; x < width; x++) {
        a[x] = 100;
        b[x] = 100;
    }
    for (let y = Math.trunc(height / 3); y < height / 2; y++) {
        for (let x = width / 4; x < width / 3; x++) a[y * width + x] = 50;
    }
    for (let s = 0; s < steps; s++) {
        step(a, b, 0.2);
        const next = a;
        a = b;
        b = next;
    }
    let total = 0;
    let peak = 0;
    for (let i = width; i < width * (height - 1); i++) {
        total += a[i];
        if (a[i] > peak && i % width !== 0 && i % width !== width - 1) peak = a[i];
    }
    console.log(Math.trunc(total * 1000));
    console.log(Math.trunc(peak * 1000000));
    console.log(Math.trunc(a[height / 2 * width + width / 2] * 1000000000));
}

main();
