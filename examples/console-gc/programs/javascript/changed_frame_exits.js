function collectNow() {
    if (typeof $262 !== "undefined") $262.gc();
    else if (typeof gc === "function") gc();
}

function finishFrame(read, owner) {
    collectNow();
    return read().name + "/" + owner.name;
}

function leaveFrame(mode, argument, ...rest) {
    const local = { name: "local-" + argument.name, child: rest[0] };
    const read = () => local;
    const other = [argument, rest[1], { name: "extra" }];
    other.push(other);
    if (mode === 0) {
        collectNow();
        return read;
    }
    if (mode === 1) {
        collectNow();
        throw { read, other };
    }
    collectNow();
    return finishFrame(read, other[1]);
}

function* parkedFrame(argument, ...rest) {
    const local = { name: "parked-" + argument.name, child: rest[0] };
    const read = () => local;
    collectNow();
    const resumed = yield read;
    collectNow();
    return finishFrame(read, resumed);
}

function runFrames() {
    const a = leaveFrame(0, { name: "a" }, { name: "b" }, { name: "c" });
    collectNow();
    console.log(a().name + "/" + a().child.name);
    try {
        leaveFrame(1, { name: "d" }, { name: "e" }, { name: "f" });
    } catch (e) {
        collectNow();
        console.log(e.read().child.name + "/" + e.other[3][0].name);
    }
    const it = parkedFrame({ name: "g" }, { name: "h" });
    const get = it.next().value;
    collectNow();
    console.log(get().child.name + "/" + it.next({ name: "i" }).value);
    collectNow();
    console.log(leaveFrame(2, { name: "j" }, { name: "k" }, { name: "l" }));
    console.log(a().child.name + "/" + get().name);
}
runFrames();
