"""Exercise native resume entries, job checkpoints and counted suspension."""
import sys

import managed
import numeric_reference
from feature_sources import LANGUAGES

# Keep one source per probe. The host appends its driver to the same body
# that the AOT compiler receives. A wait token designates a host event.
JS = {
    "override": ("generator", "f64",
                 "export function* probe(x) { try { yield x; } finally { throw x + 1; } }"),
    "cleanup": ("generator", "f64",
                "export function* probe(x) { try { yield x; } finally { return x + 1; } }"),
    "stream": ("generator", "f64",
               "export function* probe(x) { const n = yield x; return x + n; }"),
    "later": ("promise", "f64",
              "export async function probe(x) { const n = await x; return x + n; }"),
    "immediate": ("promise", "f64", "export async function probe(x) { return x + x; }"),
    "reject": ("promise", "f64", "export async function probe(x) { const n = await x; throw n + x; }"),
    "checkpoint": ("promise", "awaitable",
                   "export async function probe(x) { const n = await x; return n + 1; }"),
    "twice": ("promise", "f64",
              "export async function probe(x) { const n = await x; const m = await n; return x + n + m; }"),
}
JS["nested"] = ("generator", "f64", """function* leaf(x) { const n = yield x; return x + n; }
function* middle(x) { const n = yield* leaf(x); return x + n; }
export function* probe(x) { const n = yield* middle(x); return x + n; }""")

LUA = {"yield": ("coroutine", "f64", """local function probe(x)
    local n = coroutine.yield(x)
    return x + n
end
return probe""")}
LUA["nested"] = ("coroutine", "f64", """local function leaf(x)
    local n = coroutine.yield(x)
    return x + n
end
local function middle(x)
    local n = leaf(x)
    return x + n
end
local function probe(x)
    local n = middle(x)
    return x + n
end
return probe""")
PROBES = {
    "javascript": JS, "typescript": JS,
    "python": {
        "cleanup": ("generator", "f64", """def probe(x):
    try:
        yield x
    finally:
        return x + 1.0"""),
        "nested": ("generator", "f64", """def leaf(x):
    n = yield x
    return x + n

def middle(x):
    n = yield from leaf(x)
    return x + n

def probe(x):
    n = yield from middle(x)
    return x + n"""),
        "stream": ("generator", "f64", "def probe(x):\n    n = yield x\n    return x + n"),
        "await": ("coroutine", "awaitable", "async def probe(gate):\n    n = await gate\n    return n + 1.0"),
    },
    "lua": LUA, "luau": LUA,
    "cil": {"async_wait": ("task", "awaitable", None)},
    "gdscript": {"signal": ("task", "awaitable", """extends Node
static func probe(gate):
    var n = await gate
    return n + 1.0""")},
}
CHECKS = ("delegate", "early-close", "cancel-job", "throw", "unhandled", "fifo",
          "frame-limit", "job-limit", "wait-reject", "drop-job", "reentry")


def host_driver(lang, name, source):
    if lang == "cil":
        return None, [1, 3]
    if lang in ("javascript", "typescript"):
        if name == "override":
            return source + """
for (const action of ["next", "throw", "return"]) {
    const g = probe(4);
    console.log(g.next().value);
    try { g[action](42); } catch (e) { console.log(e); }
}
""", [4, 5] * 3
        if name == "cleanup":
            return source + """
for (const action of ["next", "throw", "return"]) {
    const g = probe(4);
    console.log(g.next().value);
    console.log(g[action](42).value);
}
""", [4, 5] * 3
        if name in ("stream", "nested"):
            return source + """
const g = probe(4);
console.log(g.next().value);
console.log(g.next(2).value);
""", [4, 14 if name == "nested" else 6]
        if name == "checkpoint":
            return source + """
let done;
const gate = new Promise(resolve => done = resolve);
probe(gate).then(x => console.log(x));
console.log(1);
done(2);
console.log(4);
""", [1, 4, 3]
        return source + """
probe(4).then(x => console.log(x), x => console.log(-x));
console.log(1);
""", [1, {"twice": 12, "reject": -8}.get(name, 8)]
    if lang == "python":
        if name == "cleanup":
            return source + """
for action in ["send", "throw"]:
    g = probe(4.0)
    print(next(g))
    try:
        if action == "send":
            g.send(42.0)
        else:
            g.throw(ValueError(42))
    except StopIteration as e:
        print(e.value)
""", [4, 5] * 2
        start = "g = probe(4.0)\nprint(next(g))" if name != "await" else """
class Gate:
    def __await__(self):
        result = yield 4.0
        return result

g = probe(Gate())
print(g.send(None))"""
        return source + "\n" + start + """
try:
    g.send(2.0)
except StopIteration as e:
    print(e.value)
""", [4, {"stream": 6, "nested": 14, "await": 3}[name]]
    if lang in ("lua", "luau"):
        entry = "probe" if name == "nested" else "outer"
        return source.removesuffix("return probe") + f"""
local function outer(x)
    local result = probe(x)
    return result + 1
end
local g = coroutine.create({entry})
local ok, x = coroutine.resume(g, 4)
assert(ok)
print(x)
ok, x = coroutine.resume(g, 2)
assert(ok)
print(x)
""", [4, 14 if name == "nested" else 7]
    if lang == "gdscript":
        return source + """

signal ready_number(value)

func consume():
    var n = await probe(ready_number)
    print(n)

func main():
    consume()
    print(1)
    ready_number.emit(2.0)
    print(4)
""", [1, 3, 4]
    raise ValueError(f"unknown reference driver {lang}")


def hosted(folder, lumen, lang, name, source):
    body, expected = host_driver(lang, name, source)
    if lang == "cil":
        lines = numeric_reference.run(lumen, source, "await")
    else:
        ref = folder / ("host-" + name + "." + numeric_reference.hosted_extension(lang))
        ref.write_text(body, encoding="utf-8")
        lines = numeric_reference.run(lumen, ref)
    outputs = [float(v) for v in lines.splitlines()]
    if outputs != expected:
        raise ValueError(f"{lang}/{name} hosted order: {outputs}, expected {expected}")
    return outputs


def contract(abi, symbol, mode, param):
    entry, = abi["exports"]
    eager = mode in ("task", "promise")
    required = {"frame_new", "frame_bank", "record_get_f64", "record_set_f64",
                "borrow_slot", "release", "throw_f64"}
    if symbol.endswith("_cleanup"):
        required.remove("throw_f64")
    nested = symbol.endswith("_nested")
    if nested:
        required.add("delegate")
    if not symbol.endswith("_immediate"):
        required.add("suspend")
    helpers = {s.removeprefix("lumen_v1_") for s in abi["imports"]}
    if (entry["symbol"] != symbol or entry["resume"] != mode
            or entry["max_generated_frames"] != (3 if nested else 2 if eager else 1)
            or entry["params"] != ["LumenContext*", "F64", "LumenHandle**"]
            or entry["result"] != "I32" or entry["awaitable"] != (0 if param == "awaitable" else None)
            or set(entry["requires"]) != set(abi["imports"])
            or helpers - {"poll"} != required):
        raise ValueError(f"{symbol} unexpected suspension ABI: {abi}")
    expected = {"aot-managed", "aot-record", "aot-resume", "aot-exception"}
    if symbol.endswith("_cleanup"):
        expected.remove("aot-exception")
    if nested:
        expected.add("aot-delegate")
    if mode == "promise":
        expected.add("aot-jobs")
    return managed.header(abi, expected)


def negative(folder, lumen, dll, language):
    if language == "cil":
        managed.compile_program(folder, lumen, dll, "size", "side-effect",
                                [dict(entry="async_effect", symbol="negative", managed=True,
                                      resume="task", params=["awaitable"])],
                                reject="unsupported CIL task")
    for name, ext, source, mode, param, reason in [
        ("rebound", "js", JS["stream"][2] + "\nprobe = () => 0;",
         "generator", "f64", "closed function declarations"),
        ("decorated", "py", "@foreign\n" + PROBES["python"]["stream"][2],
         "generator", "f64", "plain Python function"),
        ("recursive", "js", "export function* probe(x) { return yield* probe(x); }",
         "generator", "f64", "depth budget"),
        ("not-delegated", "js", JS["nested"][2].replace("yield* middle(x)", "middle(x)"),
         "generator", "f64", "expected immediate yield*"),
        ("unknown", "py", PROBES["python"]["nested"][2].replace("yield from middle(x)", "yield from other(x)"),
         "generator", "f64", "unresolved Python generator"),
        ("rebound-lua", "luau", LUA["nested"][2].replace("return probe", "leaf = middle\nreturn probe"),
         "coroutine", "f64", "immutable local functions"),
        ("mode", "js", JS["stream"][2], "promise", "f64", "suspension mode"),
        ("ordinary", "js", "export function probe(x){ return x; }",
         "generator", "f64", "expected a JS async"),
        ("protected", "js", "export function* probe(x){ try { yield x; } finally { x++; } return x; }",
         "generator", "f64", "handlers"),
        ("delegated-cleanup", "js",
         JS["cleanup"][2].replace("export function* probe", "function* leaf")
         + "\nexport function* probe(x) { return yield* leaf(x); }",
         "generator", "f64", "delegated cleanup"),
        ("conditional", "js", JS["cleanup"][2].replace("return x", "if (x) return x"),
         "generator", "f64", "handlers"),
        ("second-yield", "js", JS["cleanup"][2].replace("return x", "return (yield x)"),
         "generator", "f64", "single generator yield"),
        ("token", "js", JS["immediate"][2], "promise", "awaitable", "no await"),
        ("not-signal", "gd", PROBES["gdscript"]["signal"][2], "task", "f64",
         "expected one numeric or boolean type per parameter"),
        ("not-awaitable", "py", PROBES["python"]["await"][2], "coroutine", "f64", "expected declared host"),
        ("forged", "lua", LUA["yield"][2].replace("coroutine.yield", "other.yield"),
         "coroutine", "f64", "unproved Lua coroutine import"),
    ]:
        if ext != LANGUAGES[language]:
            continue
        src = folder / (name + "." + ext)
        src.write_text(source + "\n", encoding="utf-8")
        managed.compile_program(folder, lumen, src, "size", name,
                                [dict(entry="probe", symbol="negative", managed=True, resume=mode, params=[param])],
                                reject=reason)


if __name__ == "__main__":
    import storage
    sys.exit(storage.main(resume=sys.modules[__name__]))
