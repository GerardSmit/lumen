"""Small independent source programs for standalone AOT console probes.

All entries return a scalar so the guest driver can check the same vectors.
A feature without an equivalent fixture in a language stays untested.
"""
from textwrap import indent

from suite_inventory import DATA, read

LANGUAGES = {"javascript": "js", "typescript": "ts", "lua": "lua", "luau": "luau",
             "python": "py", "gdscript": "gd", "pascal": "pas", "cil": "dll"}

INPUTS = [(4, 2), (-3, 1), (0, 3), (5, 0)]
# Managed coverage uses the very same source files, inputs and oracle as
# the scalar matrix. An entry here becomes a required native guest test.
PLANS = {lang: read(DATA / (lang + ".json")) for lang in LANGUAGES}


def assigned(profile):
    return {lang: tuple(plan["profiles"][profile]) for lang, plan in PLANS.items()
            if plan["profiles"][profile]}


STORAGE = assigned("storage")
CALLS = assigned("calls")
# Independent expected values, including both sides of branches and zero iterations.
EXPECTED = {
    "logical_shift": [1, 9223372036854775806, 0, 5],
    "word_wrap": [-19, 4, -4, -6],
    "integer_divide": [18, -12, -3, 21],
    "minimum_quotient": [2, -9223372036854775807, 3, -9223372036854775808],
    "multiply_add": [10, -2, 3, 0],
    "divide": [4, -0.5, 3, 2.5],
    "loop": [8, -3, 0, 0],
    "helper": [10, -5, 3, 10],
    "recursion": [7, -2, 6, 5],
    "logical_and": [1, 0, 0, 0],
    "absolute": [4, 3, 0, 5],
    "heading": [1, -1, 0, 1],
    "round_and_root": [7, 2, 2, 7],
    "rounding": [8, -6, 0, 10],
    "extrema": [8, 3, 3, 5],
    "word_math": [37, -3, 32, 29],
    "elementary": [17, -8, 1, 26],
    "strings": [3, 1, 1, 3],
    "arrays": [6, -2, 3, 5],
    "closure": [6, -2, 3, 5],
    "allocation": [6, -2, 3, 5],
    "exceptions": [4, 1, 0, 5],
    "dispatch": [6, -2, 3, 5],
    "dispatch_difference": [2, -4, -3, 5],
    "list_window": [19, 25, 24, 16],
    "list_sum": [14, -8, 3, 15],
    "list_order": [2, 1, 3, 0],
    "number_map": [12, -8, -1, 17],
    "number_has": [2, 2, 2, 5],
    "number_set": [4, 4, 3, 3],
    "generic": [4, -3, 0, 5],
    "generic_type": [6, -2, 3, 5],
    # Supplementary scalar, one non-ASCII BMP character and an empty
    # alternative. The CIL fixture also embeds a zero code unit.
    "unicode": {lang: [n, 0, 0, n] for lang, n in {
        "javascript": 3, "typescript": 3, "lua": 6, "luau": 6,
        "python": 2, "gdscript": 2, "pascal": 3, "cil": 4,
    }.items()},
    "vector": [20, 10, 9, 25],
    "struct_copy": [6, -2, 3, 5],
    "signed_shift": [1, -2, 0, 5],
}


def expected(language, feature):
    values = EXPECTED[feature]
    return values[language] if isinstance(values, dict) else values


def javascript(typed):
    t = ": number" if typed else ""
    hint = "" if typed else "/** @param {number} x @param {number} y @returns {number} */\n"
    header = f"{hint}export function probe(x{t}, y{t}){t}"
    obj = "class Box { " + ("value: number; " if typed else "") + f"constructor(v{t}) {{ this.value = v; }} }}"
    bodies = {
        "multiply_add": "return x * y + y;",
        "divide": "return x / 2 + y;",
        "loop": "let s = 0; while (y > 0) { s += x; y -= 1; } return s;",
        "helper": "return twice(x) + y;",
        "recursion": "if (y <= 0) return x; return y + probe(x, y - 1);",
        "logical_and": "return x > 0 && y > 0 ? 1 : 0;",
        "absolute": "return Math.abs(x);",
        "heading": "return Math.atan2(x, 0) * 0.6366197723675814;",
        "rounding": "return Math.round(x - 0.5) + Math.floor(y / 2) + Math.ceil(x / 2) + Math.trunc((x - y) / 2);",
        "extrema": "return Math.max(Math.min(x, y), -1) + Math.sqrt(x * x) + Math.fround(y);",
        "word_math": "return Math.imul(x, y) + Math.clz32(x);",
        "elementary": "return Math.sign(x) * Math.pow(x, 2) + Math.cos(y - y);",
        "strings": "const s = x > 0 ? 'abc' : 'z'; return s.length;",
        "arrays": "const a = [x, y]; a[0] += a[1]; return a[0];",
        "closure": f"const add = (n{t}) => x + n; return add(y);",
        "allocation": "const b = new Box(x); b.value += y; return b.value;",
        "number_map": ("const m = new Map(); m.set(x, y); m.set(y, x); m.set(x, x - y); "
                       "return m.get(x) + 2 * m.get(y) + m.size;"),
        "number_has": "const m = new Map(); m.set(0, y); m.set(x, x + y); return m.has(y) ? 5 : 2;",
        "number_set": ("const s = new Set(); s.add(x).add(y); s.add(x); s.add(0); s.add(-0); "
                       "s.add(0/0); s.add(0/0); return s.size;"),
        "exceptions": "try { if (x < 0) throw x; return x; } catch (e) { return y; }",
        "dispatch": "return new Adder().add(x, y);",
        "signed_shift": "return x >> y;",
    }
    prefix = {"helper": f"function twice(v{t}){t} {{ return v * 2; }}",
              "allocation": obj, "dispatch": f"class Adder {{ add(a{t}, b{t}) {{ return a + b; }} }}"}
    return {k: prefix.get(k, "") + "\n" + header + " { " + v + " }" for k, v in bodies.items()}


def lua(typed):
    t = ": number" if typed else ""
    header = f"local function probe(x{t}, y{t}){t}\n"
    bodies = {
        "multiply_add": "return x * y + y",
        "divide": "return x / 2.0 + y",
        "loop": "local s = 0 while y > 0 do s = s + x y = y - 1 end return s",
        "helper": "return twice(x) + y",
        "recursion": "if y <= 0 then return x end return y + probe(x, y - 1)",
        "logical_and": "if x > 0 and y > 0 then return 1 end return 0",
        "absolute": "return math.abs(x)",
        "heading": "return math.atan2(x, 0) * 0.6366197723675814",
        "round_and_root": "return math.floor(x / 2) + math.ceil(y / 2) + math.sqrt(x * x)",
        "strings": "local s = 'z' if x > 0 then s = 'abc' end return #s",
        "arrays": "local a = {x, y} a[1] = a[1] + a[2] return a[1]",
        "closure": "local function add(n) return x + n end return add(y)",
        "allocation": "local b = {value=x} b.value = b.value + y return b.value",
        "exceptions": "local ok = pcall(function() if x < 0 then error('negative') end end) if ok then return x end return y",
        "dispatch": "local b = {} function b:add(n) return x + n end return b:add(y)",
    }
    prefix = {"helper": f"local function twice(v{t}){t} return v * 2 end\n"}
    return {k: prefix.get(k, "") + header + "    " + v + "\nend\nreturn probe" for k, v in bodies.items()}


def script(gd):
    bodies = {
        "multiply_add": "return x * y + y",
        "divide": "return x / 2.0 + y",
        "loop": "s = 0.0\nwhile y > 0.0:\n    s = s + x\n    y = y - 1.0\nreturn s",
        "helper": "return twice(x) + y",
        "recursion": "if y <= 0.0:\n    return x\nreturn y + probe(x, y - 1.0)",
        "logical_and": "if x > 0.0 and y > 0.0:\n    return 1.0\nreturn 0.0",
        "absolute": "return abs(x)",
        "heading": "return " + ("atan2" if gd else "angle") + "(x, 0.0) * 0.6366197723675814",
        "strings": "s = 'abc' if x > 0.0 else 'z'\nreturn len(s)",
        "arrays": "a = [x, y]\na[0] += a[1]\nreturn a[0]",
        "allocation": "b = {'value': x}\nb['value'] += y\nreturn b['value']",
        "closure": "add = func(n): return x + n\nreturn add.call(y)" if gd else "add = lambda n: x + n\nreturn add(y)",
    }
    if gd:
        bodies["round_and_root"] = "return floor(x / 2.0) + ceil(y / 2.0) + sqrt(x * x)"
    if not gd:
        bodies["exceptions"] = "try:\n    if x < 0:\n        raise ValueError()\n    return x\nexcept ValueError:\n    return y"
        bodies["dispatch"] = "return Adder().add(x, y)"
    fn = "static func" if gd else "def"
    prefix = {"heading": "" if gd else "from math import atan2 as angle\n",
              "helper": f"{fn} twice(v: float) -> float:\n    return v * 2.0\n\n",
              "dispatch": "class Adder:\n    def add(self, a, b):\n        return a + b\n\n"}
    result = {}
    for key, body in bodies.items():
        if gd and key in ("loop", "strings", "arrays", "allocation", "closure"):
            body = "var " + body
        result[key] = (("extends Node\n\n" if gd else "") + prefix.get(key, "") +
                       f"{fn} probe(x: float, y: float) -> float:\n" + indent(body, "    "))
    return result


PASCAL_WORDS = {
    "logical_shift": "x shr (y + 64)",
    "word_wrap": "not ((x shl (y + 64)) xor y)",
    "integer_divide": "(x div 2) * 10 + (x mod 2) - y",
    "minimum_quotient": "((x shl 63) div (-1)) + (x mod (-1)) + y",
}


def integer_probe(language, feature):
    return language == "pascal" and feature in PASCAL_WORDS


def pascal():
    bodies = {
        "multiply_add": "Result := x * y + y",
        "divide": "Result := x / 2.0 + y",
        "loop": "s := 0.0; while y > 0.0 do begin s := s + x; y := y - 1.0; end; Result := s",
        "helper": "Result := twice(x) + y",
        "recursion": "if y <= 0.0 then Result := x else Result := y + probe(x, y - 1.0)",
        "logical_and": "if (x > 0.0) and (y > 0.0) then Result := 1.0 else Result := 0.0",
        "absolute": "Result := Abs(x)",
        "heading": "Result := ArcTan2(x, 0.0) * 0.6366197723675814",
        "strings": "if x > 0.0 then s := 'abc' else s := 'z'; Result := Length(s)",
        "arrays": "a[0] := x; a[1] := y; a[0] := a[0] + a[1]; Result := a[0]",
        "allocation": "SetLength(a, 2); a[0] := x; a[1] := y; Result := a[0] + a[1]",
        "exceptions": "try if x < 0.0 then RaiseException(erException, 'negative'); Result := x; except Result := y; end",
    }
    locals_ = {"loop": "var s: Double;", "strings": "var s: String;",
               "arrays": "var a: array[0..1] of Double;", "allocation": "var a: array of Double;"}
    prefix = {"helper": "function twice(v: Double): Double; begin Result := v * 2.0; end;"}
    return {k: f"program Test;\n{prefix.get(k, '')}\nfunction probe(x, y: Double): Double;\n"
            f"{locals_.get(k, '')}\nbegin\n  {v};\nend;\nbegin end." for k, v in bodies.items()}


def programs():
    sources = {"javascript": javascript(False), "typescript": javascript(True),
               "lua": lua(False), "luau": lua(True), "python": script(False),
               "gdscript": script(True), "pascal": pascal()}
    for key, expr in PASCAL_WORDS.items():
        sources["pascal"][key] = ("program Test;\nfunction probe(x, y: Int64): Int64;\n"
                                  f"begin\n  Result := {expr};\nend;\nbegin end.")
    for tests in sources.values():
        if "dispatch" in tests:
            # A noncommutative implementation exposes a swapped receiver
            # window and accidental reuse of the previous method body.
            tests["dispatch_difference"] = tests["dispatch"].replace("a + b", "a - b").replace("x + n", "x - n")
        tests["unicode"] = tests["strings"].replace("'abc'", "'😀é'").replace("'z'", "''")
    return sources
