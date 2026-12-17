"""Hosted and guest adapters for original programs with native output."""
from collections import defaultdict
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

import cases
from feature_sources import LANGUAGES, PLANS
from suite_inventory import DATA, digest, local_root, read

HERE = Path(__file__).resolve().parent
IMPORTS = {
    lang: dict(binding=name, symbol="reference_line_" + ty, params=[ty], result="void", nounwind=True)
    for lang, name, ty in [("cil", "WriteLine", "i32"), ("gdscript", "print", "i64")]
}
SINKS = {
    key: dict(binding=key, symbol="reference_" + key, params=[param], result="void", nounwind=True)
    for key, param in (("out", "bytes"), ("err", "bytes"), ("integer", "i64"))
}
STREAMS = {"python", "pascal"}
CONTROL_OUTCOME = {
    "pascal": dict(stdout="-9223372036854775808\n9223372036854775807\n-9223372036854775808\n",
                   diagnostic="", status=0, integer=True),
    "python": dict(stdout="-9223372036854775808 9223372036854775807\n A\0é\n12\n",
                   diagnostic="", status=0, integer=True),
}
CONTROLS = {
    "pascal": ("main", "program Limits;\nvar x: Int64;\nbegin\n  x := 1; x := x shl 63;\n"
               "  WriteLn(IntToStr(x)); WriteLn(IntToStr(not x)); WriteLn(IntToStr(x div (-1)));\nend.\n",
               CONTROL_OUTCOME["pascal"]["stdout"]),
    "python": ("main", 'import sys\nprint(-9223372036854775808, 9223372036854775807)\n'
               'print("", "A\\x00é")\nprint(int("1_2"))\n'
               'try:\n    print("must not print", int("x"))\nfinally:\n    sys.exit(0)\n',
               CONTROL_OUTCOME["python"]["stdout"]),
    "cil": ("Program::<Main>$", "Console.WriteLine(int.MinValue);\nConsole.WriteLine(int.MaxValue);\n",
            "-2147483648\n2147483647\n"),
    "gdscript": ("main", "func main():\n\tprint(-9223372036854775807 - 1)\n\tprint(9223372036854775807)\n",
                 "-9223372036854775808\n9223372036854775807\n"),
}


def source(lang, test):
    if test is None:
        return CONTROLS[lang][1].encode()
    return (local_root(lang) / test).read_bytes().replace(b"\r\n", b"\n")


def program(lang, test, entry, data):
    if (set(data) - {"stdout", "diagnostic", "status", "integer"}
            or type(data.get("status")) is not int or data["status"] not in range(256)
            or type(data.get("integer", False)) is not bool
            or not all(isinstance(data.get(k), str) and (not data[k] or data[k].endswith("\n"))
                       for k in ("stdout", "diagnostic"))):
        raise ValueError(f"{test}: invalid script output contract")
    checks = len(data["stdout"].splitlines()) + bool(data["diagnostic"]) + 1
    stream = {"out": "out"}
    if data["diagnostic"]:
        stream["err"] = "err"
    if data.get("integer"):
        stream["integer"] = "integer"
    return dict(language=lang, test=test, entry=entry, assertions=checks, stream=stream, **data)


def outcome(row):
    if "stream" not in row:
        return row["stdout"]
    return {k: row[k] for k in ("stdout", "diagnostic", "status")}


def planned():
    """Each stdout oracle must match its original name and target assignment."""
    pinned = read(DATA / "integer-output.json")
    if pinned.keys() != IMPORTS.keys():
        raise ValueError("unrecognized output language")
    other = read(DATA / "streams.json")
    if other.keys() != STREAMS or other.keys() & pinned.keys():
        raise ValueError("unrecognized stream language")
    selected = defaultdict(list)
    for lang, tests in (pinned | other).items():
        required = PLANS[lang]["suites"][lang]["required"]
        if required.keys() != tests.keys():
            raise ValueError(f"{lang}: missing or extra output assignment")
        for test, data in tests.items():
            if lang in STREAMS:
                if lang == "pascal":
                    if set(data) != {"integer"}:
                        raise ValueError(f"{test}: use the Pascal corpus output file")
                    expected = (local_root(lang) / test).with_suffix(".out").read_text(encoding="utf-8")
                    data = dict(data, status=0, stdout=expected, diagnostic="")
                selected[lang, tuple(sorted(required[test]))].append(program(lang, test, "main", data))
                continue
            entry, expected = data
            if not re.fullmatch(r"(?:-?(?:0|[1-9][0-9]*)\n)+", expected):
                raise ValueError(f"{test}: output is not newline-terminated integers")
            selected[lang, tuple(sorted(required[test]))].append(
                dict(language=lang, test=test, entry=entry, stdout=expected,
                     assertions=len(expected.splitlines())))
    for (_, targets), scripts in sorted(selected.items()):
        for start in range(0, len(scripts), 58):
            yield dict(format="lines", targets=list(targets), scripts=scripts[start:start + 58])


def languages(spec):
    return sorted({row["language"] for row in spec["scripts"]})


def records(key, spec):
    for lang in languages(spec):
        entry, _, expected = CONTROLS[lang]
        if lang in STREAMS:
            row = program(lang, None, entry, CONTROL_OUTCOME[lang])
        else:
            row = dict(language=lang, entry=entry, test=None, stdout=expected, assertions=len(expected.splitlines()))
        yield f"harness/{key}/{lang}-bounds", dict(row, sha256=digest(source(lang, None)))
    for row in spec["scripts"]:
        lang, test = row["language"], row["test"]
        if lang == "gdscript":
            reference = (local_root(lang) / test).with_suffix(".out").read_text(encoding="utf-8")
            if reference != "GDTEST_OK\n" + row["stdout"]:
                raise ValueError(f"{test}: expected output changed")
        yield f"original/{lang}/{lang}/{test}", dict(row, sha256=digest(source(lang, test)))


def rows(key, spec):
    for name, row in records(key, spec):
        yield name, LANGUAGES[row["language"]], row["sha256"], row["assertions"], 0


def entries(key, spec):
    for name, row in records(key, spec):
        stem = "original_" + digest(name.encode())[:24]
        options = dict(stream=row["stream"]) if "stream" in row else dict(output=IMPORTS[row["language"]]["binding"])
        yield dict(source=f"inputs/{stem}.{LANGUAGES[row['language']]}", entry=row["entry"],
                   symbol=stem, closed=True, **options)


def imports(spec):
    lang, = languages(spec)
    if lang in STREAMS:
        rows = [program(lang, None, CONTROLS[lang][0], CONTROL_OUTCOME[lang]), *spec["scripts"]]
        return [s for kind, s in SINKS.items() if any(kind in row["stream"] for row in rows)]
    return [IMPORTS[lang]]


def driver(key, spec):
    declarations, checks = [], []
    for (_, row), item in zip(records(key, spec), entries(key, spec), strict=True):
        symbol = item["symbol"]
        def oracle(channel):
            data = row[channel].encode()
            name = channel + "_" + symbol
            values = ", ".join(str(b) for b in data) or "0"
            declarations.append(f"static const unsigned char {name}[] = {{{values}}};")
            return f"{name}, {len(data)}"

        if "stream" in row:
            declarations.append(f"extern int {symbol}(void);")
            call = f"check_stream({symbol}, {oracle('stdout')}, {oracle('diagnostic')}, {row['status']})"
        else:
            declarations.append(f"extern void {symbol}(void);")
            call = f"check_output({symbol}, {oracle('stdout')})"
        checks.append(f"codes[n++] = {call};")
    template = (HERE / "output.c").read_text(encoding="utf-8")
    return (template.replace("/* DECLARATIONS */", "\n".join(declarations))
            .replace("/* CHECKS */", "\n    ".join(checks)))


def build_cil(src, path, work, run):
    """Use the exact CIL corpus project with the installed SDK, as in fixture.rs."""
    project = local_root("cil").parent / "corpus" / "Prog.csproj"
    text = project.read_text(encoding="utf-8")
    major = int(run("dotnet", "--version").strip().split(".")[0])
    proj = work / project.name
    proj.write_text(re.sub(r"<TargetFramework>[^<]+", f"<TargetFramework>net{major}.0", text),
                    encoding="utf-8")
    run("dotnet", "build", proj, "-c", "Release", "-v:q", "--artifacts-path", work / "out",
        "-m:1", "-p:UseSharedCompilation=false", f"-p:Src={src.resolve()}")
    dll = work / "out/bin/Prog/release/Prog.dll"
    native = run("dotnet", dll)
    shutil.copyfile(dll, path)
    return native


def process_outcome(*args, traceback=False):
    # The script entry reports the terminal diagnostic. Hosted backtraces
    # include paths and frame locations that are checked separately.
    proc = subprocess.run(args, capture_output=True, timeout=120)
    diagnostic = proc.stderr.decode().replace("\r\n", "\n")
    if traceback and diagnostic.startswith("Traceback (most recent call last):\n"):
        diagnostic = diagnostic.splitlines(keepends=True)[-1]
    return dict(stdout=proc.stdout.decode().replace("\r\n", "\n"), diagnostic=diagnostic, status=proc.returncode)


def prepare(folder, lumen, key, spec):
    from numeric_reference import run
    observed = {}
    for (name, row), item in zip(records(key, spec), entries(key, spec), strict=True):
        lang = row["language"]
        path = folder / item["source"]
        src = path.with_suffix(".cs") if lang == "cil" else path
        src.write_bytes(source(lang, row["test"]))
        if lang == "cil":
            with tempfile.TemporaryDirectory() as work:
                actual = build_cil(src, path, Path(work), run)
            if actual != row["stdout"]:
                raise ValueError(f"{name}: .NET produced {actual!r}")
        if lang in STREAMS:
            if lang == "python":
                reference = process_outcome(sys.executable, "-I", "-S", "-B", "-X", "utf8", path, traceback=True)
                if reference != outcome(row):
                    raise ValueError(f"{name}: CPython produced {reference!r}")
            actual = process_outcome(lumen, path, traceback=lang == "python")
        else:
            actual = run(lumen, path)
        if actual != outcome(row):
            raise ValueError(f"{name}: hosted output differs: {actual!r}")
        observed[name] = actual
    return observed


def check_sources(folder, key, spec):
    assemblies = {}
    for (name, row), item in zip(records(key, spec), entries(key, spec), strict=True):
        path = folder / item["source"]
        src = path
        if row["language"] == "cil":
            src = path.with_suffix(".cs")
            assemblies[item["source"]] = digest(path.read_bytes())
        if digest(src.read_bytes()) != row["sha256"]:
            raise ValueError(f"{name}: changed output source")
    return assemblies


def validate_abi(key, spec, abi):
    wanted = {item["symbol"]: item for item in imports(spec)}
    if (abi.get("start") is not None or set(abi["imports"]) != wanted.keys()
            or abi["calling_convention"] != "C" or len(abi["native"]) != len(wanted)
            or {item["symbol"] for item in abi["native"]} != wanted.keys()):
        raise ValueError(f"{key}: incomplete output imports")
    for item in abi["native"]:
        binding = wanted[item["symbol"]]
        param = binding["params"][0]
        ty = "const uint8_t *, uint32_t" if param == "bytes" else f"int{param[1:]}_t"
        if (item["binding"] != binding["binding"] or item["unwind"] is not False
                or (param == "bytes" and (item.get("ownership") != "borrowed" or item.get("may_poll") is not False
                                          or item.get("callback") is not False))
                or item["declaration"] != f"void {item['symbol']}({ty});"):
            raise ValueError(f"{key}: wrong output declaration")
    for (_, row), item, actual in zip(records(key, spec), entries(key, spec), abi["exports"], strict=True):
        if "stream" in row:
            required = [SINKS[k]["symbol"] for k in row["stream"]]
            mode, result = "stream", "I32"
        else:
            required = [IMPORTS[row["language"]]["symbol"]]
            mode, result = "output", "void"
        if (any(item[k] != actual[k] for k in ("symbol", "entry", "source", mode))
                or actual["params"] != [] or actual["result"] != result
                or sorted(actual["requires"]) != sorted(required)):
            raise ValueError(f"{key}: unexpected output export {actual}")


def rejections(bad, lumen, language):
    if language == "python":
        return reject_python(bad, lumen)
    if language == "pascal":
        return reject_pascal(bad, lumen)
    if language == "cil":
        return reject_cil(bad, lumen)
    if language != "gdscript":
        raise ValueError(f"{language}: unknown line output adapter")
    for name, data, diagnostic in [
        ("width", "func run():\n\tprint(1.5)", "expected I64"),
        ("multiple", "func run():\n\tprint(1, 2)", "exactly one integer argument"),
        ("state", "var x = 1\nfunc run():\n\tprint(x)", "stateless GDScript class"),
        ("shadow", "func print():\n\tpass", "unshadowed print"),
    ]:
        name = "gd-" + name
        path = bad / (name + ".gd")
        path.write_text(data + "\n", encoding="utf-8")
        cases.compile_program(bad, lumen, "size", name,
                              [dict(source=path.name, entry="run", closed=True, symbol="negative", output="print")],
                              imports=[IMPORTS["gdscript"]], reject=diagnostic)
    for key, binding, imp, why in [
        ("foreign", "absent", IMPORTS["gdscript"], "expected a closed output procedure"),
        ("unwind", "print", dict(IMPORTS["gdscript"], nounwind=False), "unwind contract"),
        ("narrow", "WriteLine", IMPORTS["cil"], "no scalar representation for I32"),
    ]:
        path = bad / (key + ".gd")
        path.write_text("func run():\n\tprint(1)\n", encoding="utf-8")
        cases.compile_program(bad, lumen, "size", key,
                              [dict(source=path.name, entry="run", closed=True, output=binding, symbol="negative")],
                              imports=[imp], reject=why)


def reject_cil(bad, lumen):
    from numeric_reference import run
    # A cast cannot redefine the result or argument count of a private entry.
    path = bad / "mismatch.dll"
    path.with_suffix(".cs").write_text("""
unsafe {
    delegate*<int, int> f = &Identity;
    Console.WriteLine(f(7));
}
static int Identity(int x) => x;
static unsafe class Attempts {
    static int Id(int x) => x;
    public static long Width() {
        delegate*<int, int> f = &Id;
        return ((delegate*<int, long>)(void*)f)(1);
    }
    public static int Count() {
        delegate*<int, int> f = &Id;
        return ((delegate*<int, int, int>)(void*)f)(1, 2);
    }
}
""", encoding="utf-8")
    with tempfile.TemporaryDirectory() as work:
        build_cil(path.with_suffix(".cs"), path, Path(work), run)
    for method, why in [("Width", "int32 function pointer signature"),
                        ("Count", "function pointer does not match the call site")]:
        cases.compile_program(bad, lumen, "size", "fnptr-" + method,
                              [dict(source=path.name, entry="Attempts::" + method, symbol="negative")],
                              reject=why)


def reject_python(bad, lumen):
    for name, data, diagnostic in [
        ("import", "import pathlib\nprint(0)", "unproved Python stream statement"),
        ("shadow", "print = 2\nprint(1)", "shadowed Python stream binding"),
        ("dynamic", "print(int(input()))", "unproved Python stream operand"),
        ("local", "def f():\n    print(1)\n    print = 3\nf()", "synchronous and have no locals"),
        ("mutate", "a = [1]\na[0] = 2\nprint(a[0])", "mutable or shadowed"),
        ("keywords", "print(1, end='')", "stream keywords"),
        ("wide", "print(9223372036854775808)", "signed 64-bit integer"),
        ("recursive", "def f():\n    f()\nf()", "recursive or parameterized"),
        ("missing", "print(int('x'))", "no diagnostic stream"),
        ("no-int", "print(1)", "no signed integer stream"),
        ("unbound", "sys.exit(1)", "unresolved Python stream call"),
        ("unwind", "print('x')", "unwind contract"),
        ("wrong", "print('x')", "invalid stream binding"),
        ("arity", "print('x')", "without parameters"),
    ]:
        stem = "py-" + name
        path = bad / (stem + ".py")
        path.write_text(data + "\n", encoding="utf-8")
        stream = {k: k for k in SINKS if not (k == "err" and name == "missing" or k == "integer" and name == "no-int")}
        bindings = [dict(SINKS[k]) for k in stream]
        if name == "unwind":
            bindings[0]["nounwind"] = False
        if name == "wrong":
            bindings[0]["params"] = ["i64"]
        cases.compile_program(bad, lumen, "size", stem, [
            dict(source=path.name, entry="main", closed=True, symbol="negative",
                 stream=stream, params=["i64"] if name == "arity" else [])], imports=bindings, reject=diagnostic)


def reject_pascal(bad, lumen):
    for name, script, why in [
        ("foreign", "begin WriteLn(FloatToStr(1.25)); end.", "unsupported Pascal stream"),
        ("branch", "var x: Int64; begin x := 1; if x > 0 then WriteLn('x'); end.", "unsupported Pascal stream opcode"),
        ("zero", "var x: Int64; begin x := 1; WriteLn(IntToStr(x div 0)); end.", "nonzero constant integer divisor"),
        ("recursive", "procedure R; begin R(); end; begin R(); end.", "recursive or mismatched Pascal"),
        ("no-int", "begin WriteLn(IntToStr(7)); end.", "no signed integer stream"),
    ]:
        stem = "pas-" + name
        path = bad / (stem + ".pas")
        path.write_text("program Checks;\n" + script + "\n", encoding="utf-8")
        stream = {"out": "out"}
        if name != "no-int":
            stream["integer"] = "integer"
        cases.compile_program(bad, lumen, "size", stem, [
            dict(source=path.name, entry="main", closed=True, symbol="negative", stream=stream)],
            imports=[SINKS[k] for k in stream], reject=why)
