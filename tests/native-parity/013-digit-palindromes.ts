function digitSum(n: number): number {
    let sum = 0;
    while (n > 0) {
        sum += n % 10;
        n = Math.trunc(n / 10);
    }
    return sum;
}

function reverse(n: number): number {
    let result = 0;
    while (n > 0) {
        result = result * 10 + n % 10;
        n = Math.trunc(n / 10);
    }
    return result;
}

function reverse64(n: bigint): bigint {
    let result = 0n;
    for (; n > 0n; n /= 10n) result = BigInt.asUintN(64, result * 10n + n % 10n);
    return result;
}

function isLychrel(n: bigint): boolean {
    for (let i = 0; i < 30; i++) {
        n = BigInt.asUintN(64, n + reverse64(n));
        if (n === reverse64(n)) return false;
    }
    return true;
}

function main(): void {
    let totalDigits = 0;
    let harshad = 0;
    for (let n = 1; n <= 3_000_000; n++) {
        const sum = digitSum(n);
        totalDigits += sum;
        if (n % sum === 0) harshad++;
    }
    let palindromes = 0;
    let palindromeSum = 0;
    for (let n = 1; n <= 2_000_000; n++) {
        if (n === reverse(n)) {
            palindromes++;
            palindromeSum += n;
        }
    }
    let lychrel = 0;
    for (let n = 1n; n < 20_000n; n++) {
        if (isLychrel(n)) lychrel++;
    }
    let largestProduct = 0;
    for (let a = 900; a < 1000; a++) {
        for (let b = a; b < 1000; b++) {
            const product = a * b;
            if (product > largestProduct && product === reverse(product)) largestProduct = product;
        }
    }
    console.log(totalDigits);
    console.log(harshad);
    console.log(palindromes);
    console.log(palindromeSum);
    console.log(lychrel);
    console.log(largestProduct);
}

main();
