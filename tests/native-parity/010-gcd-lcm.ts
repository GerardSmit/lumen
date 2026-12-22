function gcd(a: number, b: number): number {
    while (b !== 0) {
        const t = a % b;
        a = b;
        b = t;
    }
    return a;
}

function lcm(a: number, b: number): number {
    return (a / gcd(a, b)) * b;
}

function main(): void {
    const n = 2000;
    let gcdSum = 0;
    let lcmSum = 0;
    let coprime = 0;
    for (let i = 1; i <= n; i++) {
        for (let j = 1; j <= n; j++) {
            const g = gcd(i, j);
            gcdSum += g;
            if (g === 1) coprime++;
        }
    }
    for (let i = 1; i <= n; i += 3) {
        for (let j = i; j <= n; j += 7) lcmSum += lcm(i, j);
    }
    let running = 1;
    let k = 1;
    while (running < 1_000_000_000_000_000) {
        k++;
        running = (running / gcd(running % k, k)) * k;
    }
    console.log(gcdSum);
    console.log(coprime);
    console.log(lcmSum);
    console.log(k);
    console.log(running);
}

main();
