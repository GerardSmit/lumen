"""Compile standalone probes independently and execute accepted exports on a console."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys

import cases
import ci
from suite_inventory import read
from feature_sources import EXPECTED, INPUTS, LANGUAGES, STORAGE, CALLS, PLANS, expected, integer_probe, programs

HERE = Path(__file__).resolve().parent
PROBES = "dotnet/bin/Probes/release/Probes"
DLL = PROBES + ".dll"


def cil_probes():
    """Only methods with an oracle and a scalar probe signature are tests.

    Script-only oracles must not synthesize missing CIL methods. C# also
    defines separate deliberately invalid methods for rejection tests.
    """
    source = (HERE / "features/Probes.cs").read_text(encoding="utf-8")
    kinds = {"int": "I32", "float": "F32", "double": "F64"}
    methods = {}
    pattern = r"(?m)^\s*public static (int|float|double)\s+(\w+)\(\1 x, \1 y\)"
    for ty, name in re.findall(pattern, source):
        if name not in EXPECTED:
            continue
        if name in methods:
            raise ValueError(f"duplicate CIL probe {name}")
        methods[name] = kinds[ty]
    return methods


def references(language):
    return [*sorted(candidates(language)), *STORAGE[language], *CALLS.get(language, ())]


def build_probes(out):
    """Compile the CIL fixture once for hosted and both native profiles."""
    out.mkdir(parents=True, exist_ok=True)
    project = HERE / "features/Probes.csproj"
    (out / "Probes.cs").write_bytes(project.with_suffix(".cs").read_bytes())
    main = out / "Entry.cs"
    calls = [f"Console.WriteLine(Probes.{test}({x}.0,{y}.0));"
             for test in references("cil") for x, y in INPUTS]
    calls.extend([
        "Console.WriteLine(PreciseCounter.GuardAdd(3));",
        "Console.WriteLine(PreciseCounter.GuardRead(1));",
        "Console.WriteLine(PreciseCounter.GuardAdd(-2));",
        "Console.WriteLine(LazyCounter.BeforeField(3));",
        "Console.WriteLine(LazyCounter.GuardField(1));",
        "for (int i = 0; i < 2; ++i) {",
        "try { Console.WriteLine(BrokenCounter.GuardBroken(4)); }",
        'catch (TypeInitializationException) { Console.WriteLine("TypeInitializationException"); }',
        "}",
    ])
    main.write_text("using System; class Entry { static void Main(string[] args) {\n"
                    'if (args.Length != 0 && args[0] == "await") { Probes.CheckAwait(); return; }\n'
                    + "\n".join(calls) + "\n}}\n", encoding="utf-8")
    ci.run("dotnet", "build", project, "-c", "Release", "-v:q", "-m:1", "-p:UseSharedCompilation=false",
           "--artifacts-path", out / "dotnet", f"-p:ProbeEntry={main.resolve()}")
    return out / DLL


def fixtures(out, selected=None, *, fresh=True, only=None):
    for language, sources in programs().items():
        if selected and language != selected:
            continue
        for feature, source in sources.items():
            if only is not None and feature not in only:
                continue
            path = out / f"{feature}.{LANGUAGES[language]}"
            if fresh:
                path.write_bytes((source + "\n").encode())
            elif path.read_bytes() != (source + "\n").encode():
                raise ValueError(f"{path}: stale fixture")
            kind = "I64" if integer_probe(language, feature) else "F64"
            yield language, feature, (path, "probe", [kind, kind], kind)
    if not selected or selected == "cil":
        dll = build_probes(out) if fresh else out / DLL
        if not fresh and (out / "Probes.cs").read_bytes() != (HERE / "features/Probes.cs").read_bytes():
            raise ValueError("stale CIL fixture")
        for feature, kind in cil_probes().items():
            if only is not None and feature not in only:
                continue
            yield "cil", feature, (dll, feature, [kind, kind], kind)

# Keep a newly broken export from becoming a green "unsupported" result.
BASELINE = {"multiply_add", "loop", "logical_and"}
EXTRA = {"javascript": {"signed_shift"}, "typescript": {"signed_shift"},
         "cil": {"helper", "absolute", "vector", "struct_copy", "signed_shift"}}


def original(language):
    divide = set() if language in {"python", "pascal"} else {"divide"}
    return BASELINE | EXTRA.get(language, set()) | divide


def candidates(language):
    return required(language) - original(language)


def required(language):
    return set(PLANS[language]["profiles"]["scalar"])


# A proof records the frontend's binding rule and the actual compiler input.
# The guest verdict still comes from the linked image for the selected target.
BINDINGS = {
    "javascript": "unique module function declaration and lexical LOAD_NAME",
    "typescript": "unique module function declaration and lexical LOAD_NAME",
    "python": "undecorated function, unique module binding, only proven built-in imports",
    "lua": "local declaration identity and read-only capture or safe import",
    "luau": "local declaration identity and read-only capture or safe import",
    "gdscript": "static method of the selected class or unshadowed builtin",
    "pascal": "procedure slot or bound native descriptor in an initializer-free program",
    "cil": "resolved static MethodId and exact double signature, no runtime lookup",
}


def proof(language, feature, source, bitcode):
    details = {
        "helper": "fixed arity, verified F64 parameters and return, direct local call",
        "recursion": "direct self edge, depth including first frame is 8, overflow traps with 0x4c000201",
        "absolute": "fixed builtin binding and exact F64 argument lowered to fabs",
        "heading": "resolved atan2 binding on both vertical axes and the origin, normalized in quarter turns",
        "round_and_root": "closed floor, ceil and square root on runtime operands",
        "rounding": "fixed rounding functions including ECMAScript ties towards positive infinity",
        "extrema": "nested min/max, square root and binary32 round-trip on live operands",
        "word_math": "ToUint32 conversion, wrapping signed product and leading zero count",
        "logical_shift": "unsigned 64-bit right shift with a runtime count masked modulo 64",
        "word_wrap": "masked left shift, xor and complement on exact signed 64-bit values",
        "integer_divide": "truncating division and signed remainder by the same nonzero literal",
        "minimum_quotient": "wrapping minimum / -1 and zero remainder without signed overflow",
        "elementary": "closed sign, exponentiation and cosine using private math imports",
        "divide": "finite nonzero F64 constant divisor, no dynamic dispatch",
        "generic": "closed method arguments resolved to System.Double before translating IL",
        "generic_type": "two distinct MethodSpecs with a closed declaring type and struct constraints",
    }
    binding = BINDINGS[language] if feature != "divide" else "constant operand"
    if integer_probe(language, feature):
        binding = "declared signed 64-bit parameters and result"
    return {"rule": details[feature], "binding": binding,
            "source_sha256": hashlib.sha256(source.read_bytes()).hexdigest(),
            "bitcode_sha256": hashlib.sha256(bitcode).hexdigest(),
            "inputs": list(map(list, INPUTS)), "expected": expected(language, feature)}


def rejection(language, feature, code, message):
    """Recognize standalone lowering diagnostics only, never generic CLI failures."""
    if feature in required(language):
        return False
    if code != 1 or len(message.splitlines()) != 1:
        return False
    return (("cannot export " in message and any(reason in message for reason in (
        "needs the runtime", "unsupported scalar", "read of unbound register",
        "expected a numeric storage address", "requires matching numeric operands",
        "arithmetic requires dynamic dispatch")))
        or message.endswith(("requires the runtime", "require the runtime",
                             "needs managed storage", "requires a managed call")))


def accepted_probe(language, feature, function, ir):
    name = f"{language}/{feature}"
    symbol = f"probe_{language}_{feature}"
    checks = [[symbol, args, value] for args, value in zip(INPUTS, expected(language, feature), strict=True)]
    return symbol, function, ir, {"name": name, "checks": checks}


def compile_probes(lumen, base, selected=None):
    report = {}
    accepted = []
    for language, feature, function in fixtures(base / "sources", selected):
        name = f"{language}/{feature}"
        symbol = f"probe_{language}_{feature}"
        explicit = {symbol} if language in ("lua", "python") else set()
        try:
            candidate = feature in candidates(language)
            ir = cases.compile_functions(lumen, {symbol: function}, explicit, [], stderr=subprocess.PIPE,
                                         closed=candidate and feature != "divide" and not integer_probe(language, feature),
                                         depth=8 if feature == "recursion" else None)
        except subprocess.CalledProcessError as err:
            reason = err.stderr.strip()
            status = "unsupported" if rejection(language, feature, err.returncode, reason) else "error"
            report[name] = {"status": status, "reason": reason or f"compiler exit {err.returncode}"}
        except (ValueError, RuntimeError, subprocess.TimeoutExpired) as err:
            report[name] = {"status": "error", "reason": str(err)}
        else:
            report[name] = {"status": "exported"}
            if candidate:
                source = base / "sources/Probes.cs" if language == "cil" else function[0]
                report[name]["proof"] = proof(language, feature, source, ir.as_bitcode())
                (base / "sources" / f"{language}-{feature}.ll").write_text(str(ir), encoding="utf-8")
            accepted.append(accepted_probe(language, feature, function, ir))
        if report[name]["status"] != "exported":
            print(name, report[name]["status"], report[name]["reason"], flush=True)
        (base / "features.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    return report, accepted


def source_files(language):
    if language == "cil":
        return ["Probes.cs", "Entry.cs", DLL, PROBES + ".deps.json", PROBES + ".runtimeconfig.json"]
    return [f"{test}.{LANGUAGES[language]}" for test in programs()[language]]


def inventory(base, language, build, report):
    names = cil_probes() if language == "cil" else programs()[language]
    if not build or set(report) != {f"{language}/{name}" for name in names}:
        raise ValueError(f"{language}: incomplete scalar inventory")
    paths = ["features.json", *("sources/" + path for path in source_files(language))]
    for feature in names:
        if report[f"{language}/{feature}"]["status"] == "exported":
            paths.append(f"modules/{feature}.bc")
    return dict(build=build, language=language, files=cases.hashes(base, paths))


def prepare_language(lumen, base, language, build):
    """Compile each probe once. No target SDK or emulator is required."""
    (base / "sources").mkdir(exist_ok=True, parents=True)
    (base / "modules").mkdir(exist_ok=True)
    path = base / "prepared.json"
    path.unlink(missing_ok=True)
    report, accepted = compile_probes(lumen, base, language)
    for _, _, ir, case in accepted:
        feature = case["name"].split("/")[1]
        (base / "modules" / (feature + ".bc")).write_bytes(ir.as_bitcode())
    stamp = inventory(base, language, build, report)
    path.write_text(json.dumps(stamp, indent=2) + "\n", encoding="utf-8")
    return any(row["status"] == "error" for row in report.values())


def load_language(base, source, language, build):
    from llvmlite import binding as llvm

    report = read(source / "features.json")
    if read(source / "prepared.json") != inventory(source, language, build, report):
        raise ValueError(f"{language}: stale build, sources or bitcode")
    accepted = []
    for lang, feature, function in fixtures(source / "sources", language, fresh=False):
        name = f"{lang}/{feature}"
        row = report[name]
        if row["status"] == "error":
            continue
        if row["status"] == "unsupported" and rejection(lang, feature, 1, row["reason"]):
            continue
        if row["status"] != "exported":
            raise ValueError(f"{name}: invalid scalar status")
        bitcode = (source / "modules" / (feature + ".bc")).read_bytes()
        ir = llvm.parse_bitcode(bitcode)
        ir.verify()
        try:
            cases.verify_signature(ir, f"probe_{lang}_{feature}", *function[1:])
        except NameError as err:
            raise ValueError(f"{name}: missing scalar definition") from err
        if feature in candidates(lang):
            path = source / "sources/Probes.cs" if lang == "cil" else function[0]
            if row["proof"] != proof(lang, feature, path, bitcode):
                raise ValueError(f"{name}: stale specialization proof")
            (base / "sources" / f"{lang}-{feature}.ll").write_text(str(ir), encoding="utf-8")
        accepted.append(accepted_probe(lang, feature, function, ir))
    for path in source_files(language):
        dest = base / "sources" / path
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source / "sources" / path, dest)
    return report, accepted


def collect(base, prepared, build):
    report, accepted = {}, []
    for lang in LANGUAGES:
        try:
            rows, probes = load_language(base, prepared / lang, lang, build)
        except (OSError, KeyError, TypeError, ValueError, RuntimeError) as err:
            print(f"{lang}: {err}", file=sys.stderr)
            names = cil_probes() if lang == "cil" else programs()[lang]
            rows = {f"{lang}/{name}": {"status": "error", "reason": str(err)} for name in names}
            probes = []
            if lang != "cil":
                # Keep independent storage and call fixtures available.
                list(fixtures(base / "sources", lang))
        report.update(rows)
        accepted.extend(probes)
    (base / "features.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return report, accepted


def prepare(lumen, base, prepared=None, build=None):
    from llvmlite import binding as llvm

    if prepared:
        report, accepted = collect(base, prepared, build)
    else:
        report, accepted = compile_probes(lumen, base)
    batches = []
    count = (len(accepted) + 59) // 60
    for i in range(count):
        folder = base / f"cases-{i + 1}"
        folder.mkdir(exist_ok=True)
        module = llvm.parse_assembly("")
        functions, tests = {}, []
        for symbol, function, ir, case in accepted[i * 60:(i + 1) * 60]:
            module.link_in(ir)
            functions[symbol] = function
            tests.append(case)
        module.verify()
        cases.save_module(folder, "cases", module)
        (folder / "driver.c").write_text(cases.driver(functions, tests), encoding="utf-8")
        (folder / "unsupported.json").write_text("[]\n", encoding="utf-8")
        cases.write_manifest(folder, [test["name"] for test in tests],
                             ("cases.bc", "driver.c", "unsupported.json"),
                             checks=len(tests) * len(INPUTS), shard=i + 1, parts=count)
        batches.append(folder)
    return batches, any(entry["status"] == "error" for entry in report.values())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, required=True)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--lumen", type=Path)
    source.add_argument("--prepared", type=Path, help="directory with prepared language artifacts")
    parser.add_argument("--language", choices=LANGUAGES, help="prepare this language without running a console")
    parser.add_argument("--build", help="required for preparing or consuming language artifacts")
    parser.add_argument("--only", choices=cases.TARGETS, nargs="+", default=cases.TARGETS)
    parser.add_argument("--archive-dir", type=Path)
    parser.add_argument("--config", type=Path)
    parser.add_argument("--timeout", type=int, default=150)
    args = parser.parse_args()
    base = args.target_dir.resolve()
    if (args.language or args.prepared) and not args.build:
        parser.error("--build is required with --language or --prepared")
    if args.language:
        if not args.lumen or args.archive_dir:
            parser.error("--language prepares only and requires --lumen")
        return int(prepare_language(args.lumen.resolve(), base, args.language, args.build))
    if not args.archive_dir:
        parser.error("--archive-dir is required for console runs")
    (base / "sources").mkdir(parents=True, exist_ok=True)
    for path in ("features.json", "reports/summary.json", "tests/index.json"):
        (base / path).unlink(missing_ok=True)
    batches, errors = prepare(args.lumen and args.lumen.resolve(), base, args.prepared, args.build)
    if not batches:
        return 1
    flags = cases.emit_batches(batches, args.only)
    if args.config:
        flags.extend(["--config", args.config])
    ci.script("ci.py", "--target-dir", base, "--archive-dir", args.archive_dir,
              "--only", *args.only, "--timeout", str(args.timeout), *flags)
    return int(errors)


if __name__ == "__main__":
    sys.exit(main())
