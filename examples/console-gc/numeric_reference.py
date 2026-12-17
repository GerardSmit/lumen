"""Check the closed numeric export corpus against hosted execution."""
import argparse
import json
from pathlib import Path
import subprocess
import sys

from feature_sources import expected as oracle, INPUTS, LANGUAGES, integer_probe, programs
from features import build_probes, references
from suite_inventory import read

HERE = Path(__file__).resolve().parent


def run(*args, **kwargs):
    proc = subprocess.run(args, text=True, capture_output=True, timeout=120, **kwargs)
    if proc.returncode:
        raise ValueError(f"{args}: {proc.stdout}\n{proc.stderr}")
    return proc.stdout


def hosted_extension(lang):
    # The minimal CLI has no Node module-kind inference. An exported
    # function is always an ES module, including in the TS reference.
    return {"javascript": "mjs", "typescript": "mts"}.get(lang, LANGUAGES[lang])


def hosted(source, lang, test=None):
    suffix = "" if integer_probe(lang, test) else ".0"
    calls = [f"probe({x}{suffix}, {y}{suffix})" for x, y in INPUTS]
    if lang == "pascal":
        body = "\n".join(f"  WriteLn({c});" for c in calls)
        return source.removesuffix("begin end.") + f"begin\n{body}\nend."
    if lang in ("javascript", "typescript"):
        return source + "\n" + "\n".join(f"console.log({c});" for c in calls)
    if lang in ("lua", "luau"):
        source = source.removesuffix("return probe")
    if lang == "gdscript":
        return source + "\n\nfunc main():\n" + "\n".join(f"    print({c})" for c in calls)
    return source + "\n" + "\n".join(f"print({c})" for c in calls)


CIL_INIT = ["7", "8", "5", "3", "10", "TypeInitializationException", "TypeInitializationException"]


def verify(lumen, out, assembly=None, selected=None):
    out.mkdir(parents=True, exist_ok=True)
    report = {}
    fixtures = programs()
    for lang in [selected] if selected else LANGUAGES:
        tests = references(lang)
        if lang == "cil":
            lines = run(lumen, assembly or build_probes(out / "cil")).splitlines()
            expected = CIL_INIT
            if lines[-len(expected):] != expected:
                raise ValueError(f"unexpected CIL static initialization: {lines}")
            report["cil/static-initialization"] = lines[-len(expected):]
            lines = lines[:-len(expected)]
            if len(lines) != len(INPUTS) * len(tests):
                raise ValueError(f"unexpected CIL output: {lines}")
        for i, test in enumerate(tests):
            if lang == "cil":
                values = lines[i * len(INPUTS):(i + 1) * len(INPUTS)]
            else:
                path = out / f"{test}.{hosted_extension(lang)}"
                path.write_text(hosted(fixtures[lang][test].rstrip(), lang, test) + "\n", encoding="utf-8")
                values = run(lumen, path).splitlines()
            parse = int if integer_probe(lang, test) else float
            result = [parse(v) for v in values]
            if result != oracle(lang, test):
                raise ValueError(f"{lang}/{test} expected {oracle(lang, test)}, got {values}")
            report[f"{lang}/{test}"] = result
            print(f"{lang}/{test} matched", flush=True)
    (out / "reference.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return report


def negatives(selected):
    """Reject dynamic binding, uncertain division and unbounded recursion."""
    sources = programs()
    js, py, lua, pas = (sources[k] for k in ("javascript", "python", "lua", "pascal"))
    probes = {
        "reassigned.js": js["helper"] + "\ntwice = x => x;",
        "duplicate.js": js["helper"] + "\nfunction twice(x) { return x; }",
        "patched.js": js["absolute"] + "\nMath.abs = x => x;",
        "patched_round.js": js["rounding"] + "\nMath.round = x => x;",
        "decorated.py": "@unknown\n" + py["helper"],
        "shadow_math.py": py["heading"] + "\ndef angle(x: float, y: float) -> float:\n    return y",
        "other_module.py": py["heading"].replace("from math ", "from other "),
        "throwing_math.py": py["heading"].replace("import atan2", "import sqrt"),
        "duplicate_math.py": "from math import atan as angle\n" + py["heading"],
        "reassigned.py": py["helper"] + "\ntwice = probe",
        "variable.py": py["divide"].replace(" / 2.0", " / y"),
        "zero.py": py["divide"].replace(" / 2.0", " / 0.0"),
        "variable.pas": pas["divide"].replace(" / 2.0", " / y"),
        "variable.integer.pas": pas["integer_divide"].replace("div 2", "div y"),
        "zero.remainder.pas": pas["integer_divide"].replace("mod 2", "mod 0"),
        "reassigned.lua": lua["helper"].replace("return probe", "twice = probe\nreturn probe"),
        "unbounded.js": js["recursion"],
        "too_deep.js": js["recursion"],
        "unbounded.py": py["recursion"],
    }
    reasons = {
        "reassigned.js": "closed JS", "duplicate.js": "already been declared",
        "patched.js": "closed JS", "patched_round.js": "closed JS", "decorated.py": "plain Python function",
        "shadow_math.py": "shadowed Python math binding",
        "other_module.py": "only a fixed Python math import",
        "throwing_math.py": "unsupported closed Python math import sqrt",
        "duplicate_math.py": "ambiguous Python math binding",
        "reassigned.py": "executable top-level", "reassigned.lua": "immutable local functions",
        "variable.integer.pas": "nonzero constant integer divisor",
        "zero.remainder.pas": "nonzero constant integer divisor",
        "too_deep.js": "between 1 and 1024",
    }
    for test, source in probes.items():
        if selected and Path(test).suffix != "." + LANGUAGES[selected]:
            continue
        reason = reasons.get(test, "requires a declared --llvm-depth" if test.startswith("unbounded.")
                             else "arithmetic requires dynamic dispatch")
        yield test, source, reason


def rejected(lumen, out, selected=None):
    out.mkdir(parents=True, exist_ok=True)
    diagnostics = {}
    for test, source, reason in negatives(selected):
        path = out / test
        path.write_text(source + "\n", encoding="utf-8")
        dest = out / (test + ".bc")
        dest.unlink(missing_ok=True)
        args = ["--llvm-closed"] if not test.startswith(("zero.", "variable.")) else []
        if path.suffix in (".lua", ".py"):
            args.extend(["--llvm-params", "f64,f64"])
        if test.startswith("too_deep"):
            args.extend(["--llvm-depth", "1025"])
        p = subprocess.run([lumen, "compile", path, "--backend", "llvm", "--llvm-console", "portable",
                            "--llvm-function", "probe", *args, "--emit", "llvm-bc", "-o", dest],
                           timeout=120, text=True, capture_output=True)
        message = p.stderr.strip()
        if p.returncode != 1 or reason not in message or len(message.splitlines()) != 1 or dest.exists():
            raise ValueError(f"{test}: expected a single export refusal, got {p.returncode} {message}")
        print(test, message)
        diagnostics[test] = message
    (out / "rejected.json").write_text(json.dumps(diagnostics, indent=2) + "\n", encoding="utf-8")
    return diagnostics


def validate(record, lang, build):
    if not build or record["build"] != build or record["language"] != lang:
        raise ValueError(f"{lang}: wrong hosted reference identity")
    expected = {f"{lang}/{name}": oracle(lang, name) for name in references(lang)}
    if lang == "cil":
        expected["cil/static-initialization"] = CIL_INIT
    if record["reference"] != expected:
        raise ValueError(f"{lang}: missing or failed hosted comparison")
    observed = record["rejected"]
    reasons = {test: reason for test, _, reason in negatives(lang)}
    if observed.keys() != reasons.keys() or any(
            not isinstance(observed[key], str) or reason not in observed[key]
            or len(observed[key].splitlines()) != 1 for key, reason in reasons.items()):
        raise ValueError(f"{lang}: missing or wrong rejection")


def merge(prepared, out, build):
    references, rejected, missing = {}, {}, []
    for lang in LANGUAGES:
        try:
            record = read(prepared / lang / "hosted.json")
            validate(record, lang, build)
        except (OSError, ValueError, KeyError, TypeError) as err:
            print(f"{lang}: {err}", file=sys.stderr)
            missing.append(lang)
            continue
        references.update(record["reference"])
        rejected.update(record["rejected"])
    (out / "negative").mkdir(exist_ok=True, parents=True)
    (out / "reference.json").write_text(json.dumps(references, indent=2) + "\n", encoding="utf-8")
    (out / "negative/rejected.json").write_text(json.dumps(rejected, indent=2) + "\n", encoding="utf-8")
    if missing:
        raise SystemExit(f"missing hosted evidence for {', '.join(missing)}")
    print(f"{len(references)} hosted references and {len(rejected)} compiler refusals verified")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--lumen", type=Path)
    source.add_argument("--prepared", type=Path)
    parser.add_argument("--language", choices=LANGUAGES)
    parser.add_argument("--build")
    parser.add_argument("--assembly", type=Path, help="reuse Probes.dll from features.py")
    args = parser.parse_args()
    if (args.language or args.prepared) and not args.build:
        parser.error("--build is required with language artifacts")
    out = args.out.resolve()
    if args.prepared:
        if args.assembly or args.language:
            parser.error("--prepared merges hosted results for every language")
        return merge(args.prepared, out, args.build)
    path = out / "hosted.json"
    path.unlink(missing_ok=True)
    refs = verify(args.lumen.resolve(), out, args.assembly, args.language)
    errors = rejected(args.lumen.resolve(), out / "negative", args.language)
    if args.language:
        record = dict(build=args.build, language=args.language, reference=refs, rejected=errors)
        validate(record, args.language, args.build)
        path.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
