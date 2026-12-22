function fib(n: number): number {
    return n < 2 ? n : fib(n - 1) + fib(n - 2);
}

function tak(x: number, y: number, z: number): number {
    if (y >= x) return z;
    return tak(tak(x - 1, y, z), tak(y - 1, z, x), tak(z - 1, x, y));
}

function ackermann(m: number, n: number): number {
    if (m === 0) return n + 1;
    if (n === 0) return ackermann(m - 1, 1);
    return ackermann(m - 1, ackermann(m, n - 1));
}

function main(): void {
    console.log(fib(30));
    console.log(tak(18, 12, 6));
    console.log(ackermann(2, 2000));
}

main();
