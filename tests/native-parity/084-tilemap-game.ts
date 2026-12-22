class Tile {

}

class Entity {
    X: number = 0;

    Y: number = 0;

    Dir: number = 0;

    Score: number = 0;

    Bumps: number = 0;

    cloneValue(): Entity { return Object.assign(Object.create(Entity.prototype) as Entity, { X: this.X, Y: this.Y, Dir: this.Dir, Score: this.Score, Bumps: this.Bumps }); }
}

const MapW: number = 128;

const MapH: number = 128;

const EntityCount: number = 256;

const Ticks: number = 40000;

let seed: number = 2024;

function NextRandom(range: number): number {
    (seed = (((Math.imul(seed, 214013) >>> 0) + 2531011) >>> 0));
    return (((((((seed >>> 16) >>> 0)) % (range >>> 0)) >>> 0)) | 0);
}

function PlaceCoin(map: Uint8Array): void {
    while (true) {
        let x: number = NextRandom(MapW);
        let y: number = NextRandom(MapH);
        if ((map[(((Math.imul(y, MapW) | 0) + x) | 0)] === 0)) {
            (map[(((Math.imul(y, MapW) | 0) + x) | 0)] = 2);
            return;
        }
    }
}

function main(): void {
    let map: Uint8Array = new Uint8Array((Math.imul(MapW, MapH) | 0));
    for (let y: number = 0; (y < MapH); (y = ((y + 1) | 0))) {
        for (let x: number = 0; (x < MapW); (x = ((x + 1) | 0))) {
            if ((((((x === 0) || (y === 0)) || (x === ((MapW - 1) | 0))) || (y === ((MapH - 1) | 0))) || (NextRandom(100) < 18))) {
                (map[(((Math.imul(y, MapW) | 0) + x) | 0)] = 1);
            }
            else {
                if ((NextRandom(100) < 10)) {
                    (map[(((Math.imul(y, MapW) | 0) + x) | 0)] = 2);
                }
                else {
                    (map[(((Math.imul(y, MapW) | 0) + x) | 0)] = 0);
                }
            }
        }
    }
    let entities: (Entity)[] = Array.from({ length: EntityCount }, () => new Entity());
    for (let i: number = 0; (i < EntityCount); (i = ((i + 1) | 0))) {
        let x: number = 0;
        let y: number = 0;
        do {
            (x = NextRandom(MapW));
            (y = NextRandom(MapH));
        }
        while ((map[(((Math.imul(y, MapW) | 0) + x) | 0)] === 1));
        (entities[i] = Object.assign(new Entity(), { X: x, Y: y, Dir: NextRandom(4) }));
    }
    let dx: Int32Array = new Int32Array([1, 0, ((-1) | 0), 0]);
    let dy: Int32Array = new Int32Array([0, 1, 0, ((-1) | 0)]);
    for (let tick: number = 0; (tick < Ticks); (tick = ((tick + 1) | 0))) {
        for (let i: number = 0; (i < EntityCount); (i = ((i + 1) | 0))) {
            let e: { value: Entity } = (() => { const _reference1 = entities; const _reference1Index = i; return { get value(): Entity { return _reference1[_reference1Index]; }, set value(_reference1Value: Entity) { _reference1[_reference1Index] = _reference1Value; } }; })();
            let nx: number = ((e.value.X + dx[e.value.Dir]) | 0);
            let ny: number = ((e.value.Y + dy[e.value.Dir]) | 0);
            let tile: number = map[(((Math.imul(ny, MapW) | 0) + nx) | 0)];
            if ((tile === 1)) {
                (e.value.Dir = (((((((e.value.Dir + 1) | 0) + (((((tick + i) | 0)) % 3) | 0)) | 0)) & 3) | 0));
                (e.value.Bumps = ((e.value.Bumps + 1) | 0));
                continue;
            }
            (e.value.X = nx);
            (e.value.Y = ny);
            if ((tile === 2)) {
                (map[(((Math.imul(ny, MapW) | 0) + nx) | 0)] = 0);
                (e.value.Score = ((e.value.Score + 1) | 0));
                PlaceCoin(map);
            }
            if ((((((((tick ^ i) | 0)) & 15) | 0)) === 0)) {
                (e.value.Dir = (((((e.value.Dir + 1) | 0)) & 3) | 0));
            }
        }
    }
    let best: number = 0;
    let total: bigint = BigInt(0);
    let bumps: bigint = BigInt(0);
    let position: bigint = BigInt(0);
    for (const e of entities) {
        (total = BigInt.asIntN(64, (total + BigInt(e.Score))));
        (bumps = BigInt.asIntN(64, (bumps + BigInt(e.Bumps))));
        (position = BigInt.asIntN(64, (position + BigInt((((Math.imul(e.X, MapW) | 0) + e.Y) | 0)))));
        (best = (Math.max(best, e.Score) | 0));
    }
    let coins: number = 0;
    for (const tile of map) {
        if ((tile === 2)) {
            (coins = ((coins + 1) | 0));
        }
    }
    console.log(String(total));
    console.log(String(best));
    console.log(String(bumps));
    console.log(String(position));
    console.log(String(coins));
    return;
}

main();
