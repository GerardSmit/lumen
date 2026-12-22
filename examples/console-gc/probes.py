"""Write the small language probes as programs with independently known output.

One program per language runs every probe of feature_sources.py over the shared input pairs, then
the suspension probes, which print the order in which a function yields, awaits and resumes. Each
probe prints its name first, so a wrong line names its cause. The Test262 programs run the listed
original scripts behind one copy of the official harness and print the scripts that throw.
"""
import json
from pathlib import Path
import re

from feature_sources import INPUTS, LANGUAGES, expected, integer_probe, programs

HERE = Path(__file__).resolve().parent
TEST262 = HERE / "programs/test262.json"
# The prelude the Test262 rules require before every script.
HARNESS = ("sta.js", "assert.js")
# Scripts per program: the code of one group has to fit in the memory of a handheld.
GROUP = 20

# Suspension probes: declarations, then the statements that print.
_ACTIONS = """for (const action of ["next", "throw", "return"]) {
    const g = probe(4);
    console.log(g.next().value);
    %s
}"""
_SEND = "const g = probe(4);\nconsole.log(g.next().value);\nconsole.log(g.next(2).value);"
_SETTLE = "probe(4).then(x => console.log(x), x => console.log(-x));\nconsole.log(1);"
JS = {
    "override": ("function* probe(x) { try { yield x; } finally { throw x + 1; } }",
                 _ACTIONS % "try { g[action](42); } catch (e) { console.log(e); }"),
    "cleanup": ("function* probe(x) { try { yield x; } finally { return x + 1; } }",
                _ACTIONS % "console.log(g[action](42).value);"),
    "stream": ("function* probe(x) { const n = yield x; return x + n; }", _SEND),
    "nested": ("""function* leaf(x) { const n = yield x; return x + n; }
function* middle(x) { const n = yield* leaf(x); return x + n; }
function* probe(x) { const n = yield* middle(x); return x + n; }""", _SEND),
    "later": ("async function probe(x) { const n = await x; return x + n; }", _SETTLE),
    "immediate": ("async function probe(x) { return x + x; }", _SETTLE),
    "reject": ("async function probe(x) { const n = await x; throw n + x; }", _SETTLE),
    "twice": ("async function probe(x) { const n = await x; const m = await n; return x + n + m; }", _SETTLE),
    "checkpoint": ("async function probe(x) { const n = await x; return n + 1; }", """let done;
const gate = new Promise(resolve => done = resolve);
probe(gate).then(x => console.log(x));
console.log(1);
done(2);
console.log(4);"""),
}

_RESUME = """for _, sent in ipairs({4, 2}) do
    local ok, value = coroutine.resume(g, sent)
    assert(ok)
    print(value)
end"""
LUA = {
    "yield": ("""local function probe(x)
    local n = coroutine.yield(x)
    return x + n
end""", "local g = coroutine.create(function(x) local result = probe(x) return result + 1 end)\n" + _RESUME),
    "nested": ("""local function leaf(x)
    local n = coroutine.yield(x)
    return x + n
end
local function middle(x)
    local n = leaf(x)
    return x + n
end""", "local g = coroutine.create(function(x) local n = middle(x) return x + n end)\n" + _RESUME),
}

_STOP = """g = probe(4.0)
print(next(g))
try:
    g.send(2.0)
except StopIteration as e:
    print(e.value)"""
PYTHON = {
    "cleanup": ("""def probe(x):
    try:
        yield x
    finally:
        return x + 1.0
""", """for action in ["send", "throw"]:
    g = probe(4.0)
    print(next(g))
    try:
        if action == "send":
            g.send(42.0)
        else:
            g.throw(ValueError(42))
    except StopIteration as e:
        print(e.value)"""),
    "nested": ("""def leaf(x):
    n = yield x
    return x + n

def middle(x):
    n = yield from leaf(x)
    return x + n

def probe(x):
    n = yield from middle(x)
    return x + n
""", _STOP),
    "stream": ("def probe(x):\n    n = yield x\n    return x + n\n", _STOP),
    "await": ("""async def probe(gate):
    n = await gate
    return n + 1.0

class Gate:
    def __await__(self):
        result = yield 4.0
        return result
""", _STOP.replace("probe(4.0)", "probe(Gate())").replace("next(g)", "g.send(None)")),
}

GDSCRIPT = {
    "signal": ("""signal ready_number(value)

static func probe(gate):
    var n = await gate
    return n + 1.0

func consume():
    var n = await probe(ready_number)
    print(n)
""", "consume()\nprint(1)\nready_number.emit(2.0)\nprint(4)"),
}

PAUSES = {"javascript": JS, "typescript": JS, "python": PYTHON, "lua": LUA, "luau": LUA, "gdscript": GDSCRIPT}
# The values each program prints, in order.
PAUSE_OUTPUT = {
    "javascript": {"override": [4, 5] * 3, "cleanup": [4, 5] * 3, "stream": [4, 6], "nested": [4, 14],
                   "later": [1, 8], "immediate": [1, 8], "reject": [1, -8], "twice": [1, 12],
                   "checkpoint": [1, 4, 3]},
    "python": {"cleanup": [4, 5] * 2, "nested": [4, 14], "stream": [4, 6], "await": [4, 3]},
    "lua": {"yield": [4, 7], "nested": [4, 14]},
    "gdscript": {"signal": [1, 3, 4]},
}
PAUSE_OUTPUT["typescript"] = PAUSE_OUTPUT["javascript"]
PAUSE_OUTPUT["luau"] = PAUSE_OUTPUT["lua"]


def parts(language):
    """Every probe of a language in order: name, declarations, statements and printed values."""
    for name, source in sorted(programs()[language].items()):
        suffix = "" if integer_probe(language, name) else ".0"
        show = {"pascal": "WriteLn({});", "javascript": "console.log({});", "typescript": "console.log({});"}
        lines = [show.get(language, "print({})").format(f"probe({x}{suffix}, {y}{suffix})") for x, y in INPUTS]
        for edge in ("extends Node\n", "program Test;\n"):
            source = source.removeprefix(edge)
        for edge in ("begin end.", "return probe"):
            source = source.rstrip().removesuffix(edge)
        yield name, source.replace("export function", "function").strip("\n") + "\n", "\n".join(lines), expected(language, name)
    for name, (source, steps) in sorted(PAUSES.get(language, {}).items()):
        yield name, source, steps, PAUSE_OUTPUT[language][name]


def rename(text, name):
    """Give the functions of one probe their own names where a language allows each name once."""
    return re.sub(r"\b(probe|twice|Adder)\b", lambda m: f"{m[1]}_{name}", text)


def program(language):
    """The combined program of a language and the lines it must print."""
    rows = list(parts(language))
    output = [line for name, _, _, values in rows for line in (name, *map(float, values))]
    if language in ("javascript", "typescript"):
        # A probe that awaits finishes before the next one starts.
        blocks = "".join(f'{{\nconsole.log("{name}");\n{source.rstrip()}\n{steps}\nawait settle();\n}}\n'
                         for name, source, steps, _ in rows)
        text = ("async function settle() { for (let i = 0; i < 8; i++) await 0; }\n"
                "async function main() {\n" + blocks + "}\nmain();\n")
    elif language in ("gdscript", "pascal"):
        say = 'print("{}")' if language == "gdscript" else "WriteLn('{}');"
        steps = "\n".join(say.format(name) + "\n" + rename(steps, name) for name, _, steps, _ in rows)
        body = "\n".join("    " + line for line in steps.splitlines())
        functions = "\n".join(rename(source, name) for name, source, _, _ in rows)
        text = (f"extends Node\n\n{functions}\nfunc main():\n{body}\n" if language == "gdscript"
                else f"program Probes;\n{functions}\nbegin\n{body}\nend.\n")
    else:
        # Later definitions replace earlier ones. Lua limits the locals of one block.
        block = "do\n{}\nend\n" if language in ("lua", "luau") else "{}\n\n"
        text = "".join(block.format(f'print("{name}")\n{source.rstrip()}\n{steps}') for name, source, steps, _ in rows)
    return text, output


def save(path, text):
    """Leave an unchanged file alone, so that its time stays."""
    path.parent.mkdir(parents=True, exist_ok=True)
    data = text.encode()
    if not path.is_file() or path.read_bytes() != data:
        path.write_bytes(data)
    return path


def write(folder):
    """Yield the language, path and expected lines of each combined program."""
    for language, suffix in LANGUAGES.items():
        text, output = program(language)
        yield language, save(folder / f"{language}.{suffix}", text), output


def difference(output, wanted):
    """Languages print the same number differently, so compare values. Empty when equal."""
    name, lines = "", output.split()
    for i, want in enumerate(wanted):
        got = lines[i] if i < len(lines) else "<end>"
        name = want if isinstance(want, str) else name
        try:
            same = got == want if isinstance(want, str) else float(got) == want
        except ValueError:
            same = False
        if not same:
            return f"{name}: expected {want}, got {got}"
    return f"unexpected output after {name}: {lines[len(wanted)]}" if len(lines) > len(wanted) else ""


def write_test262(folder, checkout):
    """Yield the name, path and expected text of each group of scripts."""
    groups = {}
    for name in json.loads(TEST262.read_text(encoding="utf-8"))["scripts"]:
        groups.setdefault("-".join(name.split("/")[:2]), []).append(name)
    harness = "".join((checkout / "harness" / f).read_text(encoding="utf-8") + "\n" for f in HARNESS)
    for group, names in groups.items():
        for index in range(0, len(names), GROUP):
            chosen = names[index:index + GROUP]
            body = []
            for name in chosen:
                source = (checkout / "test" / name).read_text(encoding="utf-8")
                header = source.partition("/*---")[2].partition("---*/")[0]
                if re.search(r"^(includes|negative|flags):", header, re.M):
                    raise ValueError(f"{name} needs more than the plain harness")
                body.append(f'run("{name}", function () {{\n{source}\n}});\n')
            text = (harness + "let passed = 0;\nfunction run(name, script) {\n"
                    "    try { script(); passed++; } catch (e) { console.log(name + ': ' + e); }\n}\n"
                    + "".join(body) + "console.log(passed + ' scripts passed');\n")
            title = f"{group}-{index // GROUP + 1}"
            yield title, save(folder / f"{title}.js", text), f"{len(chosen)} scripts passed"
