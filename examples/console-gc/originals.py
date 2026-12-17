"""Run original pinned scripts against native test imports in the guest."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys

import cases
import output
from feature_sources import LANGUAGES, PLANS
import results
from suite_inventory import DATA, SOURCES, digest, read

HERE = Path(__file__).resolve().parent
TEST262 = ("javascript", "typescript")
MODES = ("default", "strict")
IMPORT = dict(binding="assert.sameValue", symbol="reference_same_value",
              params=["f64", "f64", "bytes?"], result="u32", nounwind=True)
DECLARATION = "uint32_t reference_same_value(double, double, const uint8_t *, uint32_t);"
# These controls never enter the language pass count. Each is compiled as a
# script so arithmetic, signed zero, the callback ABI and failures are observed.
CONTROLS = {
    "signed-zero": ("assert.sameValue(-0, +0);", 1, 1),
    "nan": ("assert.sameValue(0 / 0, 0 / 0);", 1, 0),
    "mismatch": ('assert.sameValue(3 - 1, 2, "OK\\0é"); assert.sameValue(2, 3);', 2, 2),
}
INPUTS = ("cases.bc", "driver.c", "unsupported.json")


def planned():
    """Only combine scripts with identical target assignments."""
    scripts = read(DATA / "test262-scripts.json")
    groups = defaultdict(list)
    assigned = set()
    for lang in TEST262:
        for name, targets in PLANS[lang]["suites"]["test262"]["required"].items():
            info = scripts.get(name, {})
            if (set(info) != {"sha256", "assertions"} or not re.fullmatch("[0-9a-f]{64}", info["sha256"])
                    or type(info["assertions"]) is not int or info["assertions"] < 1):
                raise ValueError(f"{lang}/{name} needs a pinned source hash and assertion count")
            assigned.add(name)
            groups[lang, tuple(sorted(targets))].append(dict(language=lang, test=name, **info))
    if scripts.keys() != assigned:
        raise ValueError("unassigned original script")
    out = {}
    counts = defaultdict(int)

    def add(prefix, spec):
        lang = language(spec)
        counts[lang] += 1
        out[f"{prefix}-{lang}-{counts[lang]:03d}"] = spec

    for lang, targets in sorted(groups, key=lambda group: (group[0], -len(group[1]), group[1])):
        scripts = groups[lang, targets]
        # Allow four GC probes and three harness controls in the 64-bit report.
        for start in range(0, len(scripts), 57):
            add("set", {"targets": list(targets), "scripts": scripts[start:start + 57]})
    for spec in output.planned():
        add("lines", spec)
    return out


def language(spec):
    (lang,) = output.languages(spec)
    return lang


def languages():
    return sorted(lang for lang, plan in PLANS.items()
                  if any(policy["required"] for policy in plan["suites"].values()))


def matrix():
    active = languages()
    return {"include": [dict(language=lang, originals=lang in active, test262=lang in TEST262)
                        for lang in LANGUAGES]}


def checks(key, spec):
    return sum(row[3] for row in rows(key, spec)) * (1 if spec.get("format") == "lines" else len(MODES))


def rows(key, spec):
    if spec.get("format") == "lines":
        yield from output.rows(key, spec)
        return
    ext = LANGUAGES[language(spec)]
    for test, (source, count, failed) in CONTROLS.items():
        name = f"harness/{key}/{test}"
        yield name, ext, digest(source.encode()), count, failed
    for row in spec["scripts"]:
        name = f"original/{row['language']}/test262/{row['test']}"
        yield name, LANGUAGES[row["language"]], row["sha256"], row["assertions"], 0


def entries(key, spec):
    if spec.get("format") == "lines":
        yield from output.entries(key, spec)
        return
    for name, ext, _, _, _ in rows(key, spec):
        stem = "original_" + digest(name.encode())[:24]
        for mode in MODES:
            yield dict(source=f"inputs/{stem}.{ext}", entry="run", symbol=f"{stem}_{mode}",
                       script=mode, closed=True)


def driver(key, spec):
    if spec.get("format") == "lines":
        return output.driver(key, spec)
    declarations, checks = [], []
    exports = iter(entries(key, spec))
    for _, _, _, count, failed in rows(key, spec):
        modes = []
        for _ in MODES:
            symbol = next(exports)["symbol"]
            declarations.append(f"extern double {symbol}(void);")
            modes.append(f"check_entry({symbol}, {count}, {failed})")
        # Always execute both variants, even if the first one fails.
        checks.append(f"codes[n] = (unsigned char){modes[0]};")
        checks.extend(f"codes[n] |= (unsigned char){expr};" for expr in modes[1:])
        checks.append("++n;")
    c = (HERE / "originals.c").read_text(encoding="utf-8")
    return (c.replace('#include "cases/driver.h"', (HERE / "cases/driver.h").read_text(encoding="utf-8"))
            .replace("/* DECLARATIONS */", "\n".join(declarations))
            .replace("/* CHECKS */", "\n    ".join(checks)))


def metadata(key, spec, build, bitcode, folder=None):
    if spec.get("format") == "lines":
        pins = read(DATA / "suites.json")
        return {"build": build, "set": key, "bitcode": bitcode,
                "revisions": {lang: pins[lang]["content"] for lang in output.languages(spec)},
                "assemblies": output.check_sources(folder, key, spec), **spec}
    return {"build": build, "suite": "test262", "revision": SOURCES["test262"][1],
            "set": key, "modes": list(MODES), "bitcode": bitcode, **spec}


def verify_source(data, name, sha):
    if digest(data) != sha:
        raise ValueError(f"source differs from pinned script {name}")
    return data


def hosted(folder, tests, lumen, key, spec):
    """Check the same inputs against Test262's hosted assertion implementation."""
    from numeric_reference import run
    harness = "\n".join((tests / "harness" / filename).read_text(encoding="utf-8")
                        for filename in ("assert.js", "sta.js"))
    harness += """
const originalAssertion = assert.sameValue;
let assertions = 0, failed = 0;
assert.sameValue = function(...args) {
    ++assertions;
    return originalAssertion(...args);
};
"""
    results = {}
    files = list(entries(key, spec))
    for (name, ext, sha, count, failed), item in zip(rows(key, spec), files[::len(MODES)], strict=True):
        source = verify_source((folder / item["source"]).read_bytes(), name, sha).decode("utf-8")
        if failed:
            source = ("try {\n" + source + "\n} catch (e) { "
                      "if (!(e instanceof Test262Error)) throw e; failed = assertions; }")
        for mode in MODES:
            prefix = '"use strict";\n' if mode == "strict" else ""
            file = folder / ("host." + ext)
            file.write_text(prefix + harness + source + '\nconsole.log(assertions + " " + failed);\n',
                            encoding="utf-8")
            output = run(lumen, file).strip()
            if output != f"{count} {failed}":
                raise ValueError(f"host mismatch for {name} ({mode}): {output!r}")
            results.setdefault(name, {})[mode] = [count, failed]
            file.unlink()
    return results


def prepare(base, tests, lumen, build, selected=None):
    if selected is not None and selected not in languages():
        raise ValueError(f"no original programs assigned to {selected}")
    for key, spec in planned().items():
        if selected and language(spec) != selected:
            continue
        folder = base / key
        (folder / "origin.json").unlink(missing_ok=True)
        (folder / "inputs").mkdir(exist_ok=True, parents=True)
        exports = list(entries(key, spec))
        if spec.get("format") == "lines":
            reference = output.prepare(folder, lumen, key, spec)
            imports = output.imports(spec)
        else:
            imports = [IMPORT]
            for (name, _, sha, _, _), entry in zip(rows(key, spec), exports[::len(MODES)], strict=True):
                if name.startswith("harness/"):
                    data = CONTROLS[name.split("/")[-1]][0].encode()
                else:
                    test = name.split("/", 3)[-1]
                    data = (tests / "test" / test).read_bytes().replace(b"\r\n", b"\n")
                (folder / entry["source"]).write_bytes(verify_source(data, name, sha))
            reference = hosted(folder, tests, lumen, key, spec)
        (folder / "hosted.json").write_text(json.dumps(reference, indent=2) + "\n", encoding="utf-8")
        abi = cases.compile_program(folder, lumen, "size", "cases", exports, imports=imports)
        validate_abi(key, spec, abi)
        (folder / "driver.c").write_bytes(driver(key, spec).encode())
        (folder / "unsupported.json").write_bytes(b"[]\n")
        meta = metadata(key, spec, build, digest((folder / "cases.bc").read_bytes()), folder)
        (folder / "origin.json").write_text(json.dumps(meta, indent=2) + "\n", encoding="utf-8")
        print(key, len(spec["scripts"]), "original scripts,", len(exports), "entries including controls")
    for lang in [selected] if selected else languages():
        rejections(base, lumen, lang)


def rejections(base, lumen, lang):
    bad = base / "rejections" / lang
    bad.mkdir(exist_ok=True, parents=True)
    if lang not in TEST262:
        return output.rejections(bad, lumen, lang)
    for name, mode, text, reason in [
        ("other", "default", "assert.other(1,1);", "unresolved numeric script import"),
        ("shadow", "default", "var assert; assert.sameValue(1,1);", "unconditional native calls"),
        ("side-effect", "strict", "assert.sameValue(1,1); x = 1;", "unconditional native calls"),
        ("arity", "default", "assert.sameValue(1);", "closed numeric arguments"),
        ("coercion", "default", "assert.sameValue(+{},0);", "closed numeric arguments"),
        ("spread", "default", "assert.sameValue(...[1,1]);", "closed numeric arguments"),
        ("mutated", "default", "Math.sqrt = f; assert.sameValue(Math.sqrt(1),1);", "unconditional native calls"),
        ("message-call", "strict", "assert.sameValue(1,1,makeMessage());", "closed numeric arguments"),
        ("message-num", "default", "assert.sameValue(1,1,42);", "closed numeric arguments"),
        ("random", "strict", "assert.sameValue(Math.random(),0);", "closed numeric arguments"),
        ("member", "strict", "assert.sameValue(Other.sin(1),0);", "closed numeric arguments"),
        ("coerce-object", "default", "assert.sameValue(Math.floor({}),0);", "closed numeric arguments"),
        ("variadic", "strict", "assert.sameValue(Math.hypot(1,2,3),0);", "closed numeric arguments"),
        ("wrong-builtin", "strict", "assert.sameValue(Math.ceil(1,2),1);", "unary builtin"),
        ("octal", "strict", "assert.sameValue(010,8);", "SyntaxError"),
    ]:
        path = bad / f"{name}.{LANGUAGES[lang]}"
        path.write_text(text, encoding="utf-8")
        cases.compile_program(bad, lumen, "size", name,
                              [dict(source=path.name, entry="run", script=mode, closed=True, symbol="negative")],
                              imports=[IMPORT], reject=reason)


def validate_abi(key, spec, abi):
    if spec.get("format") == "lines":
        return output.validate_abi(key, spec, abi)
    imports = abi.get("imports", [])
    if (abi.get("start") is not None or not isinstance(imports, list)
            or len(set(imports)) != len(imports) or IMPORT["symbol"] not in imports
            or any(name != IMPORT["symbol"] and not name.startswith("lumen_math_") for name in imports)
            or abi["calling_convention"] != "C" or len(abi["native"]) != 1
            or abi["native"][0]["binding"] != IMPORT["binding"] or abi["native"][0]["unwind"] is not False
            or abi["native"][0]["symbol"] != IMPORT["symbol"]
            or abi["native"][0]["declaration"] != DECLARATION
            or abi["native"][0]["ownership"] != "borrowed"
            or abi["native"][0]["callback"] is not False or abi["native"][0]["may_poll"] is not False):
        raise ValueError(f"{key}: invalid script imports")
    required = set()
    for item, actual in zip(entries(key, spec), abi["exports"], strict=True):
        if (any(item[k] != actual[k] for k in ("symbol", "entry", "source", "script"))
                or actual["params"] != [] or actual["result"] != "F64"
                or IMPORT["symbol"] not in actual["requires"]):
            raise ValueError(f"{key}: unexpected export {actual}")
        required.update(actual["requires"])
    if required != set(imports):
        raise ValueError(f"{key}: missing or unused link requirement")



def verify_inputs(folder, key, spec, build):
    meta = read(folder / "origin.json")
    if (not build or meta != metadata(key, spec, build, digest((folder / "cases.bc").read_bytes()), folder)
            or (folder / "driver.c").read_bytes() != driver(key, spec).encode()
            or read(folder / "unsupported.json") != []):
        raise ValueError(f"{key}: stale native originals or mismatched harness")
    validate_abi(key, spec, read(folder / "cases.bc.json"))
    if spec.get("format") == "lines":
        expected = {name: output.outcome(row) for name, row in output.records(key, spec)}
        if read(folder / "hosted.json") != expected:
            raise ValueError(f"{key}: incomplete hosted output comparison")
        return
    expected = {name: {mode: [count, failed] for mode in MODES}
                for name, _, _, count, failed in rows(key, spec)}
    if read(folder / "hosted.json") != expected:
        raise ValueError(f"{key}: incomplete hosted script comparison")
    sources = list(entries(key, spec))[::len(MODES)]
    for (name, _, sha, _, _), entry in zip(rows(key, spec), sources, strict=True):
        verify_source((folder / entry["source"]).read_bytes(), name, sha)


def selection(platform):
    return {k: spec for k, spec in planned().items() if platform in spec["targets"]}


def build_set(base, folder, key, spec, platform, build):
    source = base / key
    verify_inputs(source, key, spec, build)
    shutil.copytree(source, folder, dirs_exist_ok=True)
    subprocess.run([sys.executable, "-B", HERE / "cases.py", "--out", folder,
                    "--stage", "objects", "--only", platform], check=True, timeout=300)


def emit(base, out, platform, build):
    """Build independently. Preserve diagnostics and densely number only successful batches."""
    out.mkdir(exist_ok=True, parents=True)
    (out / "reports" / "summary.json").unlink(missing_ok=True)
    chosen = selection(platform)
    errors = {}
    ready = {}
    for key, spec in chosen.items():
        folder = out / "exports" / key
        try:
            build_set(base, folder, key, spec, platform, build)
        except (OSError, KeyError, TypeError, ValueError, subprocess.SubprocessError) as err:
            errors[key] = f"{type(err).__name__}: {err}"
            print(f"{platform}/{key}: {errors[key]}", file=sys.stderr)
            continue
        ready[key] = folder
    report = dict(platform=platform, build=build, errors=errors)
    (out / "preparation.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    for n, (key, folder) in enumerate(ready.items(), 1):
        spec = chosen[key]
        names = [name for name, *_ in rows(key, spec)]
        cases.write_manifest(folder, names, INPUTS, checks=checks(key, spec), shard=n, parts=len(ready))
        cases.publish(folder, platform, folder / platform / "cases.o", read(folder / "batch.json"))
    return list(ready.values())


def available(out, platform, build):
    chosen = selection(platform)
    status = out / "preparation.json"
    if not status.is_file():
        return chosen
    record = read(status)
    errors = record.get("errors")
    if (record.get("build") != build or record.get("platform") != platform or not build
            or not isinstance(errors, dict) or not errors.keys() <= chosen.keys()
            or any(not isinstance(reason, str) or not reason.strip() for reason in errors.values())):
        raise ValueError(f"{platform}: invalid original preparation report")
    return {key: spec for key, spec in chosen.items() if key not in errors}


def complete(out, platform, build):
    observed = evidence(out, platform, build)
    assigned = sum(len(spec["scripts"]) for spec in selection(platform).values())
    return assigned > 0 and len(observed) == assigned and all(row["passed"] for row in observed.values())


def evidence(out, platform, build):
    """Return original results only after replaying the guest record checks."""
    summary = out / "reports/summary.json"
    if not summary.is_file():
        return {}
    data = read(summary)
    chosen = available(out, platform, build)
    if any("error" in data["runs"].get(stage, {}) for stage in ("config", "build")):
        return {}
    requested = [results.expected(out / "exports" / key) for key in chosen]
    plan = results.image_plan(out, requested)
    results.check_plan(plan)
    if len(plan) != len(chosen) or len(data["runs"]) != len(chosen):
        raise ValueError(f"{platform}: missing or duplicate original batch")
    verdicts = {}
    for n, (key, spec) in enumerate(chosen.items(), 1):
        run_key = f"batch-{n}/{platform}" if len(plan) > 1 else platform
        run = data["runs"].get(run_key)
        if not run:
            raise ValueError(f"{platform}: wrong original run {run_key}")
        if "error" in run:
            continue
        folder = out / "exports" / key
        verify_inputs(folder, key, spec, build)
        names = [name for name, *_ in rows(key, spec)]
        batch, extras = results.expected(folder)
        manifest, _, verdict = results.linked(out, run_key, platform, run)
        if (read(folder / "batch.json")["inputs"] != cases.hashes(folder, INPUTS)
                or plan[n - 1] != (batch, extras) or extras != names
                or batch["checks"] != checks(key, spec)
                or batch["unsupported"] or batch != manifest["batch"]
                or results.probes(platform) + names != manifest["cases"]):
            raise ValueError(f"{platform}: stale original batch {key}")
        observed = verdict["cases"]
        controls = [name for name in observed if name.startswith(("harness/", "gc/"))]
        valid = all(observed[name] for name in controls)
        for row in spec["scripts"]:
            lang, test = row["language"], row["test"]
            suite, count = (lang, 1) if spec.get("format") == "lines" else ("test262", len(MODES))
            name = f"original/{lang}/{suite}/{test}"
            if (lang, suite, test) in verdicts:
                raise ValueError(f"duplicate original result {name}")
            verdicts[lang, suite, test] = dict(passed=valid and observed[name], sha256=manifest["sha256"],
                                                set=key, assertions=row["assertions"] * count)
    return verdicts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--languages", action="store_true", help="print the CI matrix of assigned languages")
    parser.add_argument("--language", choices=languages(), help="prepare this language in isolation")
    parser.add_argument("--build")
    parser.add_argument("--sets", type=Path)
    parser.add_argument("--test262", type=Path)
    parser.add_argument("--lumen", type=Path)
    parser.add_argument("--only", choices=cases.TARGETS)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--archive-dir", type=Path)
    parser.add_argument("--config", type=Path, help="override emulator configuration")
    args = parser.parse_args()
    if args.languages:
        print(json.dumps(matrix(), separators=(",", ":")))
        return
    if not args.build or not args.sets:
        parser.error("--build and --sets are required")
    if args.config and not args.archive_dir:
        parser.error("--config requires --archive-dir")
    base = args.sets.resolve()
    if args.only:
        if not args.out or args.lumen or args.test262 or args.language:
            parser.error("--only emits already compiled sets and needs --out")
        out = args.out.resolve()
        batches = emit(base, out, args.only, args.build)
        if not batches:
            raise SystemExit("no original language batches were built")
        if args.archive_dir:
            import ci
            flags = [opt for batch in batches for opt in ("--cases", batch)]
            if args.config:
                flags.extend(["--config", args.config])
            ci.script("ci.py", "--target-dir", out, "--only", args.only, "--archive-dir",
                      args.archive_dir, "--timeout", "150", *flags)
            if not complete(out, args.only, args.build):
                raise SystemExit("original scripts or harness controls failed")
        elif len(batches) != len(selection(args.only)):
            raise SystemExit("some original language batches could not be built")
    else:
        if not args.lumen or args.archive_dir or args.out:
            parser.error("preparing original sets requires --lumen")
        if not args.test262 and (not args.language or args.language in TEST262):
            parser.error("preparing JavaScript or TypeScript requires --test262")
        prepare(base, args.test262 and args.test262.resolve(), args.lumen.resolve(), args.build, args.language)


if __name__ == "__main__":
    main()
