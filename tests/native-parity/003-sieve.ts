const limit = 4000000;

function main(): void {
    const composite = new Uint8Array(limit + 1);
    const primes = new Int32Array(limit);
    for (let i = 2; i * i <= limit; i++) {
        if (composite[i] === 0) {
            for (let j = i * i; j <= limit; j += i) composite[j] = 1;
        }
    }
    let count = 0;
    for (let i = 2; i <= limit; i++) {
        if (composite[i] === 0) primes[count++] = i;
    }
    let sum = 0;
    for (let i = 0; i < count; i++) sum += primes[i];
    let maxGap = 0;
    for (let i = 1; i < count; i++) {
        const gap = primes[i] - primes[i - 1];
        if (gap > maxGap) maxGap = gap;
    }
    let twins = 0;
    for (let i = 1; i < count; i++) {
        if (primes[i] - primes[i - 1] === 2) twins++;
    }
    console.log(count);
    console.log(sum);
    console.log(maxGap);
    console.log(twins);
}

main();
