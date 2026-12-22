import * as binary from "./support/binary.ts";

const PortalCount: number = 8;

const CorridorCount: number = 256;

const Repetitions: number = 32;

class Point {
    X: number;

    Y: number;

    constructor(X: number = 0, Y: number = 0) {
        this.X = X;
        this.Y = Y;
    }

    equals(other: Point): boolean { return this.X === other.X && this.Y === other.Y; }

    cloneValue(): Point { return Object.assign(Object.create(Point.prototype) as Point, { X: this.X, Y: this.Y }); }
}

class Portal {
    Left: Point;

    Right: Point;

    constructor(Left: Point = new Point(), Right: Point = new Point()) {
        this.Left = Left.cloneValue();
        this.Right = Right.cloneValue();
    }

    equals(other: Portal): boolean { return this.Left.equals(other.Left) && this.Right.equals(other.Right); }

    cloneValue(): Portal { return Object.assign(Object.create(Portal.prototype) as Portal, { Left: this.Left.cloneValue(), Right: this.Right.cloneValue() }); }
}

function Gate(x: number, low: number, high: number): Portal {
    return new Portal(new Point(x, high), new Point(x, low));
}

function Area(apex: Point, first: Point, second: Point): number {
    return (((Math.imul((((second.X - apex.X) | 0)), (((first.Y - apex.Y) | 0))) | 0) - (Math.imul((((first.X - apex.X) | 0)), (((second.Y - apex.Y) | 0))) | 0)) | 0);
}

function FindPath(corridor: (Portal)[], path: (Point)[]): number {
    let apex: Point = (corridor[0].Left).cloneValue();
    let left: Point = (apex).cloneValue();
    let right: Point = (apex).cloneValue();
    let leftIndex: number = 0;
    let rightIndex: number = 0;
    let count: number = 0;
    (path[(count++)] = (apex).cloneValue());
    for (let i: number = 1; (i < corridor.length); (i = ((i + 1) | 0))) {
        let gate: Portal = (corridor[i]).cloneValue();
        if ((Area((apex).cloneValue(), (right).cloneValue(), (gate.Right).cloneValue()) <= 0)) {
            if ((((_left: Point | null, _right: Point | null) => _left === _right || (_left !== null && _right !== null && _left.equals(_right)))(apex, right) || (Area((apex).cloneValue(), (left).cloneValue(), (gate.Right).cloneValue()) > 0))) {
                (right = (gate.Right).cloneValue());
                (rightIndex = i);
            }
            else {
                (path[(count++)] = (left).cloneValue());
                (apex = (left).cloneValue());
                (left = ((right = (apex).cloneValue())).cloneValue());
                (i = (rightIndex = leftIndex));
                continue;
            }
        }
        if ((Area((apex).cloneValue(), (left).cloneValue(), (gate.Left).cloneValue()) >= 0)) {
            if ((((_left: Point | null, _right: Point | null) => _left === _right || (_left !== null && _right !== null && _left.equals(_right)))(apex, left) || (Area((apex).cloneValue(), (right).cloneValue(), (gate.Left).cloneValue()) < 0))) {
                (left = (gate.Left).cloneValue());
                (leftIndex = i);
            }
            else {
                (path[(count++)] = (right).cloneValue());
                (apex = (right).cloneValue());
                (left = ((right = (apex).cloneValue())).cloneValue());
                (i = (leftIndex = rightIndex));
            }
        }
    }
    let goal: Point = (corridor[corridor.length - 1].Left).cloneValue();
    if (!(((_left: Point | null, _right: Point | null) => _left === _right || (_left !== null && _right !== null && _left.equals(_right)))(path[((count - 1) | 0)], goal))) {
        (path[(count++)] = (goal).cloneValue());
    }
    return count;
}

function Run(input: (Portal)[], start: number): number {
    let path: (Point)[] = Array.from({ length: PortalCount }, () => new Point());
    let hash: number = 2166136261;
    for (let i: number = 0; (i < CorridorCount); (i = ((i + 1) | 0))) {
        let offset: number = (Math.imul(((((((i + start) | 0)) % CorridorCount) | 0)), PortalCount) | 0);
        let count: number = FindPath(input.slice(offset, (offset + PortalCount)), path);
        (hash = (Math.imul((((hash ^ (count >>> 0)) >>> 0)), 16777619) >>> 0));
        for (let j: number = 0; (j < count); (j = ((j + 1) | 0))) {
            (hash = (Math.imul((((hash ^ (path[j].X >>> 0)) >>> 0)), 16777619) >>> 0));
            (hash = (Math.imul((((hash ^ (path[j].Y >>> 0)) >>> 0)), 16777619) >>> 0));
        }
    }
    return hash;
}

function Next(state: { value: number }): number {
    (state.value = (((Math.imul(state.value, 1664525) >>> 0) + 1013904223) >>> 0));
    return ((((state.value >>> 26) >>> 0)) | 0);
}

function main(): void {
    let directed: (Portal)[] = [Gate(0, 0, 0), Gate(4, ((-3) | 0), 3), Gate(8, 5, 8), Gate(12, 7, 9), Gate(16, ((-6) | 0), ((-2) | 0)), Gate(20, ((-8) | 0), ((-5) | 0)), Gate(24, 3, 7), Gate(28, 0, 0)];
    let expected: (Point)[] = [new Point(0, 0), new Point(8, 5), new Point(12, 7), new Point(16, ((-2) | 0)), new Point(20, ((-5) | 0)), new Point(24, 3), new Point(28, 0)];
    let path: (Point)[] = Array.from({ length: PortalCount }, () => new Point());
    let count: number = FindPath(directed, path);
    if ((!binary.arrayEqual(path.slice(0, count), expected))) {
        throw new Error("Main returned " + 1);
    }
    let input: (Portal)[] = Array.from({ length: (Math.imul(CorridorCount, PortalCount) | 0) }, () => new Portal());
    let state: number = 1987;
    for (let i: number = 0; (i < input.length); (i = ((i + PortalCount) | 0))) {
        let start: number = ((Next({ get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } }) - 32) | 0);
        (input[i] = (Gate(0, start, start)).cloneValue());
        for (let j: number = 1; (j < ((PortalCount - 1) | 0)); (j = ((j + 1) | 0))) {
            let center: number = ((Next({ get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } }) - 32) | 0);
            let width: number = ((2 + ((Next({ get value(): number { return state; }, set value(_reference3Value: number) { state = _reference3Value; } }) % 12) | 0)) | 0);
            (input[((i + j) | 0)] = (Gate((Math.imul(4, j) | 0), ((center - width) | 0), ((center + width) | 0))).cloneValue());
        }
        let goal: number = ((Next({ get value(): number { return state; }, set value(_reference4Value: number) { state = _reference4Value; } }) - 32) | 0);
        (input[((((i + PortalCount) | 0) - 1) | 0)] = (Gate((Math.imul(4, (((PortalCount - 1) | 0))) | 0), goal, goal)).cloneValue());
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + BigInt(Run(input, rep)))));
    }
    console.log(String(checksum));
    return;
}

main();
