const n = 240;

function multiply(a: Float64Array, b: Float64Array, c: Float64Array, size: number): void {
    for (let i = 0; i < c.length; i++) c[i] = 0;
    for (let i = 0; i < size; i++) {
        for (let k = 0; k < size; k++) {
            const aik = a[i * size + k];
            for (let j = 0; j < size; j++) c[i * size + j] += aik * b[k * size + j];
        }
    }
}

function main(): void {
    const a = new Float64Array(n * n);
    const b = new Float64Array(n * n);
    const c = new Float64Array(n * n);
    for (let i = 0; i < n; i++) {
        for (let j = 0; j < n; j++) {
            a[i * n + j] = ((i * 7 + j * 3) % 17) / 16 - 0.5;
            b[i * n + j] = ((i * 5 + j * 11) % 23) / 22 - 0.25;
        }
    }
    multiply(a, b, c, n);
    multiply(c, a, b, n);
    let trace = 0;
    for (let i = 0; i < n; i++) trace += b[i * n + i];
    let sum = 0;
    for (const value of b) sum += value;
    console.log(Math.trunc(trace * 1000));
    console.log(Math.trunc(sum * 1000));
    console.log(Math.trunc(b[n * n - 1] * 1000000));
}

main();
