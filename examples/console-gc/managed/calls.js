function leaf(x, y) {
    if (x < 0) throw x;
    return x + y;
}

function middle(x, y) {
    return leaf(x, y);
}

export function through(x, y) {
    return middle(x, y);
}

export function nested(x, y) {
    try {
        try {
            return through(x, y);
        } catch (inner) {
            throw inner - y;
        }
    } catch (outer) {
        return outer + 2;
    }
}

export function cleanup(x, y) {
    const owned = [x];
    try {
        return through(owned[0], y);
    } finally {
        if (y < 0) throw y;
    }
    return 99;
}

export function factory(x, y) {
    return n => {
        x = x + n;
        return x;
    };
}

export function guarded(x, y) {
    const f = n => {
        if (n < 0) throw x;
        return n + x;
    };
    try {
        return f(y);
    } catch (e) {
        return e - y;
    }
}
