// The saved address is invalid even when the change comes through an alias.
function invalidate(other, how) {
    if (how === 0) Object.freeze(other);
    if (how === 1) Object.defineProperty(other, "x", {
        configurable: true,
        get() { return this.y + 100; },
        set(value) { this.y = 2 * value; }
    });
    if (how === 2) {
        delete other.x;
        other.z = 77;
    }
}
function writeAfterChange(p, alias, how, callback) {
    "use strict";
    let sum = 0, caught = 0;
    for (let i = 0; i < 80; ++i) {
        sum += p.x;
        if (i === 40) {
            if (callback) callback(alias, how);
            else if (how === 0) Object.freeze(alias);
            else if (how === 1) Object.defineProperty(alias, "x", { value: 55, writable: false });
            else {
                delete alias.x;
                alias.z = 77;
            }
        }
        try { p.x = i + 1; } catch (e) {
            if (!(e instanceof TypeError)) throw e;
            caught++;
        }
        sum += p.x;
    }
    return [sum, caught, p.x, p.y, p.z, Object.keys(p).join("/")].join(",");
}
for (let how = 0; how < 3; ++how) {
    const a = { x: 0, y: 1 }, b = { x: 0, y: 1 };
    console.log(writeAfterChange(a, a, how, null));
    console.log(writeAfterChange(b, b, how, invalidate));
}
