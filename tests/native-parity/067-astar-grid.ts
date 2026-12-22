class Node {
    F: number = 0;

    G: number = 0;

    Cell: number = 0;

    constructor(f: number = 0, g: number = 0, cell: number = 0) {
        (this.F = f);
        (this.G = g);
        (this.Cell = cell);
    }

    cloneValue(): Node { return Object.assign(Object.create(Node.prototype) as Node, { F: this.F, G: this.G, Cell: this.Cell }); }
}

const Width: number = 1024;

const Height: number = 1024;

const Cells: number = (Math.imul(Width, Height) | 0);

const Searches: number = 8;

let seed: number = 271828;

function NextRandom(): number {
    (seed = (((Math.imul(seed, 1103515245) >>> 0) + 12345) >>> 0));
    return ((seed >>> 8) >>> 0);
}

function Push(heap: (Node)[], count: { value: number }, item: Node): void {
    let i: number = (count.value++);
    while ((i > 0)) {
        let parent: number = (((((i - 1) | 0)) / 2) | 0);
        if ((heap[parent].F <= item.F)) {
            break;
        }
        (heap[i] = (heap[parent]).cloneValue());
        (i = parent);
    }
    (heap[i] = (item).cloneValue());
}

function Pop(heap: (Node)[], count: { value: number }): Node {
    let top: Node = (heap[0]).cloneValue();
    let last: Node = (heap[(count.value = ((count.value - 1) | 0))]).cloneValue();
    let i: number = 0;
    while (true) {
        let child: number = (((Math.imul(2, i) | 0) + 1) | 0);
        if ((child >= count.value)) {
            break;
        }
        if (((((child + 1) | 0) < count.value) && (heap[((child + 1) | 0)].F < heap[child].F))) {
            (child = ((child + 1) | 0));
        }
        if ((last.F <= heap[child].F)) {
            break;
        }
        (heap[i] = (heap[child]).cloneValue());
        (i = child);
    }
    (heap[i] = (last).cloneValue());
    return (top).cloneValue();
}

function Heuristic(cell: number, gx: number, gy: number): number {
    return (((Math.abs(((((cell % Width) | 0) - gx) | 0)) | 0) + (Math.abs(((((cell / Width) | 0) - gy) | 0)) | 0)) | 0);
}

function AStar(wall: (boolean)[], best: Int32Array, heap: (Node)[], start: number, goal: number, expanded: { value: number }): number {
    let around: Int32Array = new Int32Array(4);
    for (let i: number = 0; (i < best.length); (i = ((i + 1) | 0))) {
        (best[i] = 2147483647);
    }
    let gx: number = ((goal % Width) | 0);
    let gy: number = ((goal / Width) | 0);
    let count: number = 0;
    (best[start] = 0);
    Push(heap, { get value(): number { return count; }, set value(_reference1Value: number) { count = _reference1Value; } }, new Node(Heuristic(start, gx, gy), 0, start));
    while ((count > 0)) {
        let cur: Node = (Pop(heap, { get value(): number { return count; }, set value(_reference2Value: number) { count = _reference2Value; } })).cloneValue();
        if ((cur.G > best[cur.Cell])) {
            continue;
        }
        if ((cur.Cell === goal)) {
            return cur.G;
        }
        (expanded.value = ((expanded.value + 1) | 0));
        let x: number = ((cur.Cell % Width) | 0);
        let y: number = ((cur.Cell / Width) | 0);
        let g: number = ((cur.G + 1) | 0);
        let neighbours: number = 0;
        if ((x > 0)) {
            (around[(neighbours++)] = ((cur.Cell - 1) | 0));
        }
        if ((x < ((Width - 1) | 0))) {
            (around[(neighbours++)] = ((cur.Cell + 1) | 0));
        }
        if ((y > 0)) {
            (around[(neighbours++)] = ((cur.Cell - Width) | 0));
        }
        if ((y < ((Height - 1) | 0))) {
            (around[(neighbours++)] = ((cur.Cell + Width) | 0));
        }
        for (const n of around.subarray(0, neighbours)) {
            if ((wall[n] || (g >= best[n]))) {
                continue;
            }
            (best[n] = g);
            Push(heap, { get value(): number { return count; }, set value(_reference3Value: number) { count = _reference3Value; } }, new Node(((g + Heuristic(n, gx, gy)) | 0), g, n));
        }
    }
    return ((-1) | 0);
}

function main(): void {
    let wall: (boolean)[] = new Array<boolean>(Cells).fill(false);
    let best: Int32Array = new Int32Array(Cells);
    let heap: (Node)[] = Array.from({ length: (Math.imul(4, Cells) | 0) }, () => new Node());
    for (let i: number = 0; (i < Cells); (i = ((i + 1) | 0))) {
        (wall[i] = (((NextRandom() % 100) >>> 0) < 28));
    }
    let total: bigint = BigInt(0);
    let expanded: number = 0;
    let unreachable: number = 0;
    for (let s: number = 0; (s < Searches); (s = ((s + 1) | 0))) {
        let start: number = ((((NextRandom() % Cells) >>> 0)) | 0);
        let goal: number = ((((NextRandom() % Cells) >>> 0)) | 0);
        (wall[start] = false);
        (wall[goal] = false);
        let cost: number = AStar(wall, best, heap, start, goal, { get value(): number { return expanded; }, set value(_reference4Value: number) { expanded = _reference4Value; } });
        if ((cost < 0)) {
            (unreachable = ((unreachable + 1) | 0));
        }
        else {
            (total = BigInt.asIntN(64, (total + BigInt(cost))));
        }
    }
    console.log(String(total));
    console.log(String(expanded));
    console.log(String(unreachable));
    return;
}

main();
