const amount = 1000000;
const modulus = 1000000007;

function main(): void {
    const coins = new Int32Array(12);
    let seed = 2024;
    coins[0] = 1;
    for (let i = 1; i < coins.length; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        coins[i] = 2 + (seed >>> 10) % 997;
    }
    const ways = new Int32Array(amount + 1);
    const fewest = new Int32Array(amount + 1);
    ways[0] = 1;
    for (let a = 1; a <= amount; a++) fewest[a] = amount + 1;
    for (const coin of coins) {
        for (let a = coin; a <= amount; a++) {
            let w = ways[a] + ways[a - coin];
            if (w >= modulus) w -= modulus;
            ways[a] = w;
        }
    }
    for (let a = 1; a <= amount; a++) {
        let best = fewest[a];
        for (const coin of coins) {
            if (coin <= a && fewest[a - coin] + 1 < best) best = fewest[a - coin] + 1;
        }
        fewest[a] = best;
    }
    let fewestSum = 0;
    for (let a = 0; a <= amount; a += 1000) fewestSum += fewest[a];
    console.log(ways[amount]);
    console.log(ways[Math.trunc(amount / 7)]);
    console.log(fewest[amount]);
    console.log(fewest[amount - 1]);
    console.log(fewestSum);
}

main();
