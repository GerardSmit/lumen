function rebuildField(other, value) {
    delete other.x;
    other.added = value + 1;
    other.x = value;
}

function throughAlias(p, other) {
    const first = p.x;
    delete other.x;
    other.extra = 7;
    other.x = 2;
    const second = p.x;
    rebuildField(other, 3);
    return first + "/" + second + "/" + p.x;
}

function throughGetter(p, other) {
    const source = {
        get change() {
            rebuildField(other, 5);
            return 4;
        }
    };
    const first = p.x;
    const from = source.change;
    const second = p.x;
    Object.defineProperty(other, "x", {
        configurable: true,
        get() { return this.added + 1; }
    });
    const third = p.x;
    rebuildField(other, 8);
    return first + "/" + from + "/" + second + "/" + third + "/" + p.x;
}

function throughException(p, other) {
    const first = p.x;
    try {
        rebuildField(other, 9);
        throw other;
    } catch (e) {
        const second = p.x;
        delete e.x;
        const missing = p.x === undefined;
        e.x = 10;
        return first + "/" + second + "/" + missing + "/" + p.x;
    }
}

function joinedReads(p, other, change) {
    let total = 0;
    for (let i = 0; i < 6; i++) {
        if (i < 3) total += p.x;
        if (change && i === 3) {
            other.extra = 12;
            rebuildField(other, 20);
        }
        total += p.x + p.y;
        p.y = i + 1;
    }
    return total + "/" + p.x + "/" + p.y;
}

function switchedReceiver(a, b) {
    let p = a;
    let total = 0;
    for (let i = 0; i < 6; i++) {
        if (i === 3) p = b;
        total += p.x;
        p.x = i + 1;
    }
    return total + "/" + a.x + "/" + b.x;
}

const row = { x: 1, y: 0 };
console.log(throughAlias(row, row));
console.log(throughGetter(row, row));
console.log(throughException(row, row));
console.log(joinedReads(row, row, false));
row.y = 0;
console.log(joinedReads(row, row, true));
console.log(switchedReceiver({ x: 1 }, { y: 1, x: 20 }));
