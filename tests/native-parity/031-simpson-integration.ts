function integrand(x: number, k: number): number {
    return x * x * x - k * x + Math.sqrt(1 + x * x) / (1 + k * x * x);
}

function simpson(a: number, b: number, k: number, n: number): number {
    const h = (b - a) / n;
    let sum = integrand(a, k) + integrand(b, k);
    for (let i = 1; i < n; i++) {
        const x = a + i * h;
        if ((i & 1) !== 0) sum += 4 * integrand(x, k);
        else sum += 2 * integrand(x, k);
    }
    return sum * h / 3;
}

function main(): void {
    let checksum = 0;
    for (let k = 1; k <= 10; k++) {
        const result = simpson(-1, 0.5 * k, k, 1000000);
        const scaled = Math.trunc(result * 1000000000);
        console.log(scaled);
        checksum += scaled * k;
    }
    console.log(checksum);
}

main();
