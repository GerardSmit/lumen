// What functions of the library do, for calls that the compiler can put them in place of. Each function has the name
// of the intrinsic that it does the same as. The others are parts of those behind them.
//
// The program may have changed anything it can reach, so nothing here looks up a method. `__host.call(f, receiver, ...)`,
// `__host.append(list, item)`, `__host.append(list)` for a hole, `__host.size(list)` and a loop over `__host.pairs(map)`
// are single operations here. The receiver is an ordinary list, or a map or set, when one of these begins. The
// functions that are given can change it.
'use strict';

function ListForEach(f, self) {
    const count = __host.size(this);
    for (let i = 0; i < count; i += 1) {
        const item = this[i];
        if (item !== undefined || i in this) __host.call(f, self, item, i, this);
    }
}

function ListMap(f, self) {
    const count = __host.size(this), made = [];
    for (let i = 0; i < count; i += 1) {
        const item = this[i];
        if (item !== undefined || i in this) __host.append(made, __host.call(f, self, item, i, this));
        else __host.append(made);
    }
    return made;
}

function ListFilter(f, self) {
    const count = __host.size(this), made = [];
    for (let i = 0; i < count; i += 1) {
        const item = this[i];
        if (item !== undefined || i in this) {
            if (__host.call(f, self, item, i, this)) __host.append(made, item);
        }
    }
    return made;
}

function ListFlatMap(f, self) {
    const count = __host.size(this), made = [];
    for (let i = 0; i < count; i += 1) {
        const item = this[i];
        if (item !== undefined || i in this) {
            const part = __host.call(f, self, item, i, this);
            if (__host.isList(part)) {
                const inner = __host.size(part);
                for (let k = 0; k < inner; k += 1) {
                    const piece = part[k];
                    if (piece !== undefined || k in part) __host.append(made, piece);
                }
            } else __host.append(made, part);
        }
    }
    return made;
}

function ListSome(f, self) {
    const count = __host.size(this);
    for (let i = 0; i < count; i += 1) {
        const item = this[i];
        if (item !== undefined || i in this) {
            if (__host.call(f, self, item, i, this)) return true;
        }
    }
    return false;
}

function ListEvery(f, self) {
    const count = __host.size(this);
    for (let i = 0; i < count; i += 1) {
        const item = this[i];
        if (item !== undefined || i in this) {
            if (!__host.call(f, self, item, i, this)) return false;
        }
    }
    return true;
}

// A search also looks at the elements that are missing.
function ListFind(f, self) {
    const count = __host.size(this);
    for (let i = 0; i < count; i += 1) {
        const item = this[i];
        if (__host.call(f, self, item, i, this)) return item;
    }
}

function ListFindIndex(f, self) {
    const count = __host.size(this);
    for (let i = 0; i < count; i += 1) if (__host.call(f, self, this[i], i, this)) return i;
    return -1;
}

function ListFindLast(f, self) {
    for (let i = __host.size(this); i > 0;) {
        i -= 1;
        const item = this[i];
        if (__host.call(f, self, item, i, this)) return item;
    }
}

function ListFindLastIndex(f, self) {
    for (let i = __host.size(this); i > 0;) {
        i -= 1;
        if (__host.call(f, self, this[i], i, this)) return i;
    }
    return -1;
}

function ListReduce(f, ...first) {
    const count = __host.size(this);
    let i = 0, value = first[0];
    if (first.length === 0) {
        for (;; i += 1) {
            // Nothing has happened yet, so the library can say what is wrong.
            if (i >= count) return __host.listReduce(this, f);
            value = this[i];
            if (value !== undefined || i in this) break;
        }
        i += 1;
    }
    for (; i < count; i += 1) {
        const item = this[i];
        if (item !== undefined || i in this) value = f(value, item, i, this);
    }
    return value;
}

function ListReduceRight(f, ...first) {
    let i = __host.size(this), value = first[0];
    if (first.length === 0) {
        for (;;) {
            if (i <= 0) return __host.listReduceRight(this, f);
            i -= 1;
            value = this[i];
            if (value !== undefined || i in this) break;
        }
    }
    while (i > 0) {
        i -= 1;
        const item = this[i];
        if (item !== undefined || i in this) value = f(value, item, i, this);
    }
    return value;
}

// The members of a set are keys and values.
function MapForEach(f, self) {
    for (const [key, value] of __host.pairs(this)) __host.call(f, self, value, key, this);
}

function ListFrom(items, f, self) {
    // What can be iterated is left to the library, and so is a length that has to be converted or is too large.
    if (items === undefined || items === null || items[Symbol.iterator] !== undefined) return __host.listFrom(items, f, self);
    const count = items.length;
    if (!__host.isInteger(count) || !(count >= 0 && count <= 16777216)) return __host.listFrom(items, f, self);
    const made = [];
    for (let i = 0; i < count; i += 1) __host.append(made, __host.call(f, self, items[i], i));
    return made;
}

// Merge two runs of the same length from both ends. The comparisons at one end do not wait for those at the other. Each
// end takes as many as there are in one run, so it cannot get past the runs. When the ends do not meet, `f` contradicts
// itself, and nothing is done.
function meets(places, values, left, middle, end, out, f) {
    let right = middle, lastLeft = middle - 1, lastRight = end - 1, lastOut = out + (end - left) - 1;
    do {
        const a = places[left], b = places[right], order = f(values[b], values[a]) - 0;
        const c = places[lastLeft], d = places[lastRight], lastOrder = f(values[d], values[c]) - 0;
        const afterLeft = left + 1, afterRight = right + 1, beforeLeft = lastLeft - 1, beforeRight = lastRight - 1;
        let place, lastPlace;
        if (order < 0) {
            place = b;
            right = afterRight;
        } else {
            place = a;
            left = afterLeft;
        }
        places[out] = place;
        out += 1;
        if (lastOrder < 0) {
            lastPlace = c;
            lastLeft = beforeLeft;
        } else {
            lastPlace = d;
            lastRight = beforeRight;
        }
        places[lastOut] = lastPlace;
        lastOut -= 1;
    } while (out < lastOut);
    return left > lastLeft && right > lastRight;
}

// Merge ever longer runs of positions, so that no element moves before `f` has compared them all. When it throws, the
// list is as it was. The positions lie in a list with room for two orders: one is read while the other is written.
function sorted(list, target, f) {
    const length = __host.size(list), values = __host.sortValues(list), count = __host.size(values);
    const places = __host.sortPlaces(count);
    let from = 0, to = count;
    for (let width = 1; width < count; width += width) {
        // Two runs from `low` on. The last ones can be shorter, or missing.
        for (let low = 0; low < count;) {
            let left = from + low, out = to + low;
            low += width;
            if (!(low < count)) low = count;
            const middle = from + low;
            low += width;
            if (!(low < count)) low = count;
            const end = from + low;
            let right = middle;
            // Two longer runs are often in order as they are, and are merged from both ends when they are not.
            if (right < end && (width < 8 || f(values[places[right]], values[places[middle - 1]]) - 0 < 0)) {
                if (width >= 8 && end === middle + width && meets(places, values, left, middle, end, out, f)) continue;
                while (true) {
                    const a = places[left], b = places[right];
                    const order = f(values[b], values[a]) - 0;
                    // Which one comes first cannot be predicted, so all that depends on it is chosen without a jump.
                    const afterLeft = left + 1, afterRight = right + 1;
                    let place;
                    if (order < 0) {
                        place = b;
                        right = afterRight;
                    } else {
                        place = a;
                        left = afterLeft;
                    }
                    places[out] = place;
                    out += 1;
                    if (!(left < middle) || !(right < end)) break;
                }
            }
            for (; left < middle; left += 1, out += 1) places[out] = places[left];
            for (; right < end; right += 1, out += 1) places[out] = places[right];
        }
        const other = from;
        from = to;
        to = other;
    }
    return __host.sortDone(target, values, places, from, length);
}

// A few elements are put in their places one by one.
function placed(list, target, f) {
    const length = __host.size(list), values = __host.sortValues(list), count = __host.size(values);
    for (let i = 1; i < count; i += 1) {
        const item = values[i];
        let at = i;
        for (; at > 0; at -= 1) {
            const before = values[at - 1];
            if (!(f(item, before) - 0 < 0)) break;
            values[at] = before;
        }
        values[at] = item;
    }
    return __host.sortDone(target, values, undefined, 0, length);
}

function ListSort(f) { return __host.size(this) < 8 ? placed(this, this, f) : sorted(this, this, f); }

function ListSorted(f) { return __host.size(this) < 8 ? placed(this, undefined, f) : sorted(this, undefined, f); }
