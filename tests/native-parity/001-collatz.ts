function collatzSteps(n: number): number {
    // The test's trajectories stay below 2^53. The bitwise test only needs the low bit.
    let steps = 0;
    while (n !== 1) {
        n = (n & 1) !== 0 ? 3 * n + 1 : n / 2;
        steps++;
    }
    return steps;
}

function main(): void {
    let total = 0;
    let longest = 0;
    let longestStart = 0;
    for (let i = 1; i < 300000; i++) {
        const steps = collatzSteps(i);
        total += steps;
        if (steps > longest) {
            longest = steps;
            longestStart = i;
        }
    }
    console.log(total);
    console.log(longest);
    console.log(longestStart);
}

main();
