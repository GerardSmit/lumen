function isPrime(n: number): boolean {
    if (n < 2) return false;
    if (n % 2 === 0) return n === 2;
    for (let d = 3; d * d <= n; d += 2) {
        if (n % d === 0) return false;
    }
    return true;
}

function main(): void {
    let count = 0;
    let sum = 0;
    let last = 0;
    let maxGap = 0;
    for (let n = 2; n < 600000; n++) {
        if (!isPrime(n)) continue;
        count++;
        sum += n;
        if (last !== 0 && n - last > maxGap) maxGap = n - last;
        last = n;
    }
    console.log(count);
    console.log(sum);
    console.log(last);
    console.log(maxGap);
}

main();
