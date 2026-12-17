"""Managed call graph and landing-pad controls for storage.py --calls."""
import json

import cases
import managed
import numeric_reference
from feature_sources import LANGUAGES

CHECKS = ("direct", "throw-across-calls", "nested", "finally", "replacement", "closure-lifetime",
          "closure-refusal", "closure-throw", "preallocated-dispatch", "owned-throw", "scalar")
KINDS = {
    "closure": ({"bind", "invoke", "record_get_f64", "record_set_f64", "record_new", "release",
                 "borrow_slot", "poll"}, ("aot-managed", "aot-call", "aot-record")),
    "dispatch": ({"bind", "invoke", "release", "borrow_slot", "poll"}, ("aot-managed", "aot-call")),
    "object_error": ({"throw_ref", "catch_ref", "record_new", "release", "borrow_slot", "poll"},
                     ("aot-managed", "aot-record", "aot-exception")),
    "literal_error": ({"throw_ref", "catch_ref", "string_new", "release", "borrow_slot", "poll"},
                      ("aot-managed", "aot-string", "aot-exception")),
    "exceptions": ({"throw_f64", "catch_f64", "poll"}, ("aot-managed", "aot-exception")),
}


def service(language, probe):
    if probe in {"dispatch", "dispatch_difference"}:
        # The local Lua table method captures x. The other receivers
        # have no observable constructor or instance storage.
        return "closure" if language in {"lua", "luau"} else "dispatch"
    if probe == "exceptions":
        if language in {"cil", "python"}:
            return "object_error"
        if language in {"lua", "luau", "pascal"}:
            return "literal_error"
    return probe


def rejections(folder, lumen, dll, sources, language):
    methods = [
        ("delegate_pair", "delegate_pair has unproved operations"),
        ("dispatch_init", "constructor contains user code"),
        ("dispatch_flip", "unproved operations"),
        ("wrong_exception", "unproved CIL exception type")
    ]
    changes = [
        ("dispatch.js", "different-key", ".add(x, y)", ".sub(x, y)", "outside proven class layout"),
        ("dispatch.ts", "uses-this", "return a + b", "return this.x + b", "receiver-dependent"),
        ("dispatch.py", "decorated-method", "    def add", "    @staticmethod\n    def add", "plain Python function"),
        ("dispatch.py", "uses-self", "return a + b", "return self.x + b", "receiver-dependent"),
        ("dispatch.lua", "wrong-method", "return b:add(y)", "return b:sub(y)", "unproved Lua method"),
        ("dispatch.luau", "mutated-method", "return b:add(y)", "b.add=nil return b:add(y)", "unproved Lua method"),
        ("exceptions.py", "wrong-type", "except ValueError", "except TypeError", "unproved Python exception type"),
        ("exceptions.py", "exception-arg", "raise ValueError()", "raise ValueError(x)", "matching default Python exception"),
        ("exceptions.lua", "wrong-error", "error('negative')", "print('negative')", "unproved Lua error binding"),
        ("exceptions.luau", "nonliteral", "error('negative')", "error(x)", "literal Lua error"),
        ("exceptions.pas", "different-code", "erException", "erNullPointerException", "unproved Pascal exception code"),
    ]
    managed.rejection_group(folder, lumen, dll, sources, methods, changes, language=language)


def contract(report, symbol, kind):
    required, features = KINDS[kind]
    entry, = report["exports"]
    if (entry["symbol"] != symbol or entry["params"] != ["LumenContext*", "F64", "F64", "F64*"]
            or entry["result"] != "I32" or set(entry["requires"]) != set(report["imports"])
            or set(report["imports"]) != {"lumen_v1_" + s for s in required}):
        raise ValueError(f"{symbol} has an unexpected call ABI: {report}")
    return managed.header(report, features)


CONTROL_ENTRIES = ("through", "nested", "cleanup", "factory", "guarded")
EXPECTED = ["6", "throw -3", "6", "-2", "6", "throw -3", "throw -8", "throw -8", "5", "9", "5", "7"]


def hosted(folder, lumen, source):
    path = folder / "calls.mjs"
    path.write_text(source.read_text(encoding="utf-8") + """
function check(f, x, y) {
    try { console.log(f(x, y)); }
    catch (e) { console.log("throw " + e); }
}
check(through, 4, 2);
check(through, -3, 1);
check(nested, 4, 2);
check(nested, -3, 1);
check(cleanup, 4, 2);
check(cleanup, -3, 1);
check(cleanup, 4, -8);
check(cleanup, -3, -8);
const f = factory(3, 0);
console.log(f(2));
console.log(f(4));
check(guarded, 3, 2);
check(guarded, 3, -4);
""", encoding="utf-8")
    outputs = numeric_reference.run(lumen, path).splitlines()
    if outputs != EXPECTED:
        raise ValueError(f"unexpected hosted call results: {outputs}")
    (folder / "hosted.json").write_text(json.dumps(outputs) + "\n", encoding="utf-8")


def prepare_controls(folder, lumen):
    source = managed.HERE / "calls.js"
    hosted(folder, lumen, source)
    entries = [dict(entry=name, symbol="control_" + name, managed=True, params=["f64", "f64"])
               for name in CONTROL_ENTRIES]
    # Use the same scalar control in this multi-export image as in its
    # matched numeric-only link. It must not import a status or context.
    scalar_source = folder / "scalar.js"
    scalar_source.write_text("export function sum(x, y) { return x + y; }\n", encoding="utf-8")
    entries.append(dict(source=str(scalar_source), entry="sum", symbol="control_scalar", params=["f64", "f64"]))
    managed.compile_program(folder, lumen, source, "size", "controls", entries)


def controls(folder):
    from llvmlite import binding as llvm
    from suite_inventory import read

    if read(folder / "hosted.json") != EXPECTED:
        raise ValueError("unexpected call control outcomes")
    abi = read(folder / "controls.bc.json")
    expected = {"aot-managed", "aot-call", "aot-record", "aot-array", "aot-exception"}
    if [row["entry"] for row in abi["exports"]] != [*CONTROL_ENTRIES, "sum"]:
        raise ValueError("missing call control")
    code = llvm.parse_bitcode((folder / "controls.bc").read_bytes())
    code.verify()
    for entry in abi["exports"]:
        name = entry["entry"]
        symbol = "control_scalar" if name == "sum" else "control_" + name
        if entry["symbol"] != symbol:
            raise ValueError(f"{name}: mismatched export name")
        cases.verify_signature(code, symbol, name, entry["params"], entry["result"])
        if name == "sum":
            if entry["requires"] or entry["params"] != ["F64", "F64"] or entry["result"] != "F64":
                raise ValueError(f"lost scalar calling convention: {entry}")
        else:
            out = "LumenHandle**" if name == "factory" else "F64*"
            if entry["params"] != ["LumenContext*", "F64", "F64", out] or entry["result"] != "I32":
                raise ValueError(f"incorrect output type for {name}: {entry}")
            if name == "through" and entry["max_generated_frames"] != 3:
                raise ValueError("unproven call depth")
    scalar = str(code.get_function("control_scalar"))
    if "call " in scalar or "fadd double" not in scalar:
        raise ValueError("unexpected scalar slow path: " + scalar)
    return code, managed.header(abi, expected)


def extra_rejections(folder, lumen, language):
    if language == "javascript":
        for name, body, reason in [
            ("recursive", "return other(x,y);", "depth budget"),
            ("wrong-arity", "const f = n => x + n; return f(y, y);", "call signature"),
            ("unknown", "return missing(x, y);", "unresolved JS function"),
            ("capture", "let z = y; const f = n => z + n; return f(x);", "parameter cells"),
        ]:
            path = folder / (name + ".js")
            prelude = "function other(x,y) { return probe(x,y); }\n" if name == "recursive" else ""
            path.write_text(prelude + "export function probe(x,y) { " + body + " }\n", encoding="utf-8")
            managed.compile_program(folder, lumen, path, "size", name,
                                    [dict(entry="probe", symbol="bad", managed=True, params=["f64", "f64"])],
                                    reject=reason)
    for suffix, prefix, reason in [
        ("py", "def probe(x: float, y: float) -> float:\n    x = y\n    add = lambda n: x + n\n    return add(y)\n",
         "unproved Python cell initialization"),
        ("gd", "extends Node\nstatic func probe(x: float, y: float) -> float:\n"
               "    x = y\n    var f = func(n): return x + n\n    return f.call(y)\n",
         "closure creation preceded"),
    ]:
        if suffix != LANGUAGES[language]:
            continue
        name = "reassigned-" + suffix
        path = folder / (name + "." + suffix)
        path.write_text(prefix, encoding="utf-8")
        managed.compile_program(folder, lumen, path, "size", name,
                                [dict(entry="probe", symbol="bad", managed=True, params=["f64", "f64"])],
                                reject=reason)
    if language != "gdscript":
        return
    path = folder / "wrong-guard.gd"
    path.write_text("extends Node\nstatic func probe(x: float, y: float) -> float:\n"
                    "    var f = func(n: int): return x + n\n    return f.call(y)\n", encoding="utf-8")
    managed.compile_program(folder, lumen, path, "size", "wrong-guard",
                            [dict(entry="probe", symbol="bad", managed=True, params=["f64", "f64"])],
                            reject="parameter 1 requires I64")
