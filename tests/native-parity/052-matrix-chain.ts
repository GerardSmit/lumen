function main(): void {
    const n = 400;
    const dims = new Int32Array(n + 1);
    // At most (n - 1) products of three dimensions from 5 through 100.
    const cost = new Int32Array(n * n);
    const split = new Int32Array(n * n);
    let seed = 99;
    for (let i = 0; i <= n; i++) {
        seed ^= seed << 13;
        seed ^= seed >>> 17;
        seed ^= seed << 5;
        dims[i] = 5 + (seed >>> 0) % 96;
    }
    for (let length = 2; length <= n; length++) {
        for (let i = 0; i + length - 1 < n; i++) {
            const j = i + length - 1;
            let best = -1;
            let bestK = i;
            for (let k = i; k < j; k++) {
                const candidate = cost[i * n + k] + cost[(k + 1) * n + j] + dims[i] * dims[k + 1] * dims[j + 1];
                if (best < 0 || candidate < best) {
                    best = candidate;
                    bestK = k;
                }
            }
            cost[i * n + j] = best;
            split[i * n + j] = bestK;
        }
    }
    let diagonal = 0;
    for (let i = 0; i + 1 < n; i++) diagonal += cost[i * n + i + 1];
    console.log(cost[n - 1]);
    console.log(split[n - 1]);
    console.log(cost[(n / 2) * n + n - 1]);
    console.log(diagonal);
}

main();
