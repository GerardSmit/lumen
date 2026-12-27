// Warm the misses on plain receivers before mixing in boxes at the same sites.
function scan() {
    const plain = { tag: 1 }, changed = { tag: 2 };
    const box = new String("ab"), empty = new String("");
    const child = Object.create(box), parent = { tag: 3 }, grandchild = Object.create(parent);
    box.tag = empty.tag = child.tag = grandchild.tag = 4;
    const receivers = [plain, changed, box, child, empty, grandchild,
        { tag: 5, length: 7, 0: "z", absent: 9 }, { tag: 6 }];
    const results = [];
    let sum = 0;
    for (let i = 0; i < 8192; ++i) {
        if (i === 2048) Object.setPrototypeOf(changed, box);
        if (i === 4096) Object.setPrototypeOf(parent, box);
        if (i === 5120) box.absent = 3;
        if (i === 6144) Object.setPrototypeOf(changed, empty);
        if (i === 7168) delete box.absent;
        const o = receivers[i & (i < 2048 ? 1 : 7)];
        const length = o.length, first = o[0], missing = o.absent;
        const presence = ('length' in o) + 2 * (0 in o) + 4 * ('absent' in o);
        const own = Object.hasOwn(o, 'length') + 2 * Object.hasOwn(o, 0) + 4 * Object.hasOwn(o, 'absent');
        sum = (sum * 31 + (length === undefined ? 11 : length) + 16 * presence + 128 * own
            + 1024 * (first === undefined ? 0 : first.charCodeAt(0))
            + 131072 * (missing === undefined ? 0 : missing)) | 0;
        if ((i & 1023) === 1023) {
            results.push(sum);
            sum = 0;
        }
    }
    return results.join(' ');
}
console.log(scan());
