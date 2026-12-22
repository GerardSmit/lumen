const n = 360;
const infinity = 1 << 29;
let seed = 99991;

function nextRandom(): number {
    seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
    return seed >>> 8;
}

function main(): void {
    const dist = new Int32Array(n * n);
    for (let i = 0; i < n; i++) {
        for (let j = 0; j < n; j++) {
            if (i === j) dist[i * n + j] = 0;
            else if (nextRandom() % 16 === 0) dist[i * n + j] = 1 + nextRandom() % 500;
            else dist[i * n + j] = infinity;
        }
    }
    for (let k = 0; k < n; k++) {
        for (let i = 0; i < n; i++) {
            const dik = dist[i * n + k];
            if (dik === infinity) continue;
            for (let j = 0; j < n; j++) {
                const through = dik + dist[k * n + j];
                if (through < dist[i * n + j]) dist[i * n + j] = through;
            }
        }
    }
    let total = 0;
    let unreachable = 0;
    let diameter = 0;
    for (const distance of dist) {
        if (distance >= infinity) {
            unreachable++;
            continue;
        }
        total += distance;
        diameter = Math.max(diameter, distance);
    }
    console.log(total);
    console.log(unreachable);
    console.log(diameter);
}

main();
