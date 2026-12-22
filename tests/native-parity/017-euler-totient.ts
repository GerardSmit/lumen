const limit = 3_000_000;

function totient(n: number): number {
    let result = n;
    for (let p = 2; p * p <= n; p++) {
        if (n % p !== 0) continue;
        while (n % p === 0) n /= p;
        result -= Math.trunc(result / p);
    }
    if (n > 1) result -= Math.trunc(result / n);
    return result;
}

function main(): void {
    const phi = new Uint32Array(limit + 1);
    for (let i = 0; i <= limit; i++) phi[i] = i;
    for (let i = 2; i <= limit; i++) {
        if (phi[i] !== i) continue;
        for (let j = i; j <= limit; j += i) phi[j] -= Math.trunc(phi[j] / i);
    }
    let phiSum = 0;
    for (let i = 1; i <= limit; i++) phiSum += phi[i];
    let mismatches = 0;
    let directSum = 0;
    for (let n = 1; n <= 60_000; n++) {
        const value = totient(n);
        directSum += value;
        if (value !== phi[n]) mismatches++;
    }
    let bestN = 1;
    let bestNumerator = 1;
    let bestDenominator = 1;
    for (let n = 2; n <= limit; n++) {
        if (n * bestDenominator > bestNumerator * phi[n]) {
            bestNumerator = n;
            bestDenominator = phi[n];
            bestN = n;
        }
    }
    console.log(phiSum);
    console.log(directSum);
    console.log(mismatches);
    console.log(bestN);
    console.log(phi[limit]);
}

main();
