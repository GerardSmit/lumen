function powMod(value: bigint, exponent: number, modulus: bigint): bigint {
    let result = 1n;
    let base = value % modulus;
    while (exponent > 0) {
        if ((exponent & 1) !== 0) result = result * base % modulus;
        base = base * base % modulus;
        exponent >>>= 1;
    }
    return result;
}

function isWitness(a: bigint, n: number): boolean {
    let d = n - 1;
    let s = 0;
    while ((d & 1) === 0) {
        d >>>= 1;
        s++;
    }
    const modulus = BigInt(n);
    let x = powMod(a, d, modulus);
    if (x === 1n || x === modulus - 1n) return false;
    for (let r = 1; r < s; r++) {
        x = x * x % modulus;
        if (x === modulus - 1n) return false;
    }
    return true;
}

function isPrime(n: number): boolean {
    if (n < 2) return false;
    if (n % 2 === 0) return n === 2;
    for (const a of [2n, 7n, 61n]) {
        if (a % BigInt(n) !== 0n && isWitness(a, n)) return false;
    }
    return true;
}

function main(): void {
    const start = 4_000_000_000;
    let count = 0;
    let sum = 0;
    let largest = 0;
    for (let n = start; n < start + 400_000; n++) {
        if (isPrime(n)) {
            count++;
            sum += n;
            largest = n;
        }
    }
    let fermatLiars = 0;
    for (let n = 3; n < 200_000; n += 2) {
        if (powMod(2n, n - 1, BigInt(n)) === 1n && !isPrime(n)) fermatLiars++;
    }
    let chain = 1n;
    for (let i = 0; i < 100_000; i++) chain = powMod(chain + 3n, 65537, 2147483647n);
    console.log(count);
    console.log(sum);
    console.log(largest);
    console.log(fermatLiars);
    console.log(chain.toString());
}

main();
