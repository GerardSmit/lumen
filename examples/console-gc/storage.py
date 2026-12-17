"""Compile the managed subset per frontend. Keep every rejection visible."""
import argparse
import json
import re
from pathlib import Path
import sys

import cases
import managed
import managed_inputs
from feature_sources import INPUTS, LANGUAGES, STORAGE, CALLS

CONTROLS = ["cycle", "table", "number-keys", "prefix-sum", "utf16", "code-points", "bytes", "encoding", "indexing"]
COMMON = {"lumen_v1_borrow_slot", "lumen_v1_release", "lumen_v1_poll"}
NUMBER_KEYS = {
    "number_map": {"new", "set", "get", "len"},
    "number_set": {"new", "set", "len"},
    "number_has": {"new", "set", "has"},
}
SERVICES = {
    **{kind: {"number_map_" + op for op in ops} for kind, ops in NUMBER_KEYS.items()},
    "array": {"array_new_f64", "array_set_f64", "array_get_f64"},
    "array-sum": {"array_new_f64", "array_set_f64", "array_sum_f64"},
    "record": {"record_new", "record_get_f64", "record_set_f64"},
    "table": {"map_new", "map_set", "map_get"},
    "string": {"string_new", "string_len"},
}


def service(language, probe):
    if probe in NUMBER_KEYS:
        return probe
    if probe in ("strings", "unicode"):
        return "string"
    if probe in ("list_sum", "list_order"):
        return "array-sum"
    if probe in ("arrays", "list_window") or language == "pascal":
        return "array"
    return "record" if language in {"cil", "javascript", "typescript"} else "table"


def contract(report, symbol, kind):
    required = COMMON | {"lumen_v1_" + name for name in SERVICES[kind]}
    entry, = report["exports"]
    if (entry["symbol"] != symbol or entry["params"] != ["LumenContext*", "F64", "F64", "F64*"]
            or entry["result"] != "I32" or set(entry["requires"]) != required
            or set(report["imports"]) != required):
        raise ValueError(f"{symbol} has an unexpected storage ABI: {report}")
    feature = "number-map" if kind in NUMBER_KEYS else kind
    features = {"aot-managed", "aot-" + feature}
    if feature == "array-sum":
        features.add("aot-array")
    return managed.header(report, features)


def negative(folder, lumen, dll, sources, language):
    if language == "cil":
        for method, reason in [("Id", "open generic method"), ("reference_marker", "managed")]:
            managed.compile_program(folder, lumen, dll, "size", "reject-" + method,
                                    [dict(entry=method, symbol="negative", closed=True)], reject=reason)
    methods = [
        ("fake_length", "unproved call on a managed string"),
        ("lone_surrogate", "unpaired surrogate"),
        ("custom_ctor", "constructor contains user code"),
        ("finalizable", "expected a sealed class"),
        ("narrow_field", "only exact double record fields"),
        ("wrong_key", "expected the framework Dictionary<double, double>"),
        ("duplicate_add", "unsupported closed dictionary member Add"),
        ("sized_dictionary", "direct default constructor"),
        ("wrong_list", "expected the framework List<double>"),
        ("read_spare_slot", "index outside proven dense storage"),
        ("list_remove", "unsupported closed list member RemoveAt"),
        ("empty_average", "average of an empty list needs an exception"),
        ("user_sum", "unproved numeric sequence reduction"),
    ]
    changes = [
        ("number_map.js", "absent-key", "m.get(x)", "m.get(x + y)", "definitely present numeric key"),
        ("number_map.js", "wrong-method", "m.set(x, y);", "m.add(x);", "wrong collection receiver"),
        ("number_map.js", "many-keys", "m.set(x, y);", "m.set(x, y);" * 7, "bounded table profile"),
        ("number_map.js", "iterable", "new Map()", "new Map(x)", "unproved JS constructor argument"),
        ("number_map.js", "shadow-map", "export function probe", "function Map() {}\nexport function probe",
         "unproved JS collection binding"),
        ("allocation.js", "active-field", "this.value = v;", "this.value = v; this.value++;", "constructor contains user code"),
        ("allocation.js", "wrong-field", "return b.value;", "return b.other;", "property outside proven class layout"),
        ("strings.py", "wrong-length", "len(s)", "len(x)", "unproven managed reference"),
    ]
    managed.rejection_group(folder, lumen, dll, sources, methods, changes, language=language)
    if language == "python":
        strings = sources / "strings.py"
        managed.reject_managed(folder, lumen, strings, "shadowed-length", "shadowed Python len",
                               text="def len(x):\n    return 17.0\n" + strings.read_text(encoding="utf-8"))
        py = sources / "arrays.py"
        managed.reject_managed(folder, lumen, py, "float-index", "integral literal index",
                               text=py.read_text(encoding="utf-8").replace("a[0]", "a[0.0]"))
    if language != "javascript":
        return
    js = (sources / "arrays.js").read_text(encoding="utf-8")
    for test, index, reason in [("growth", "2", "outside proven dense"),
                                ("negative", "-1", "outside proven dense"),
                                ("fraction", "0.5", "integral literal index"),
                                ("dynamic", "x", "unproved dynamic index")]:
        source = folder / (test + ".js")
        source.write_text(js.replace("a[0] +=", f"a[{index}] +="), encoding="utf-8")
        managed.compile_program(folder, lumen, source, "size", test,
                                [dict(entry="probe", symbol="negative", managed=True)], reject=reason)


def profile(calls=False, resume=None):
    if resume:
        return managed_inputs.Suite("suspension", resume.PROBES, resume.CHECKS, resume)
    if calls:
        import calls as control
        return managed_inputs.Suite("calls", CALLS, control.CHECKS, control)
    return managed_inputs.Suite("storage", STORAGE, tuple(CONTROLS), sys.modules[__name__])


def chunks(accepted, checks):
    """Leave room in the 64-byte verdict for up to four platform controls."""
    if len(checks) >= 60:
        raise ValueError("too many controls in one managed image")
    first = 60 - len(checks)
    if accepted:
        yield accepted[:first]
    for start in range(first, len(accepted), 60):
        yield accepted[start:start + 60]


def publish(folder, suite, group, headers, report, controls, index, parts, extra):
    from llvmlite import binding as llvm

    merged = llvm.parse_assembly("")
    names = [suite.name + "/" + name for name in suite.checks] if controls else []
    count = len(names)
    declarations, driver, vectors = [], [], {}
    if controls and extra:
        merged.link_in(extra[0])
    for job, _, code in group:
        merged.link_in(code)
        symbol = job.symbol
        row = report[job.label]
        if job.param:
            declarations.append(f"extern Status {symbol}(Context *, double, Handle **);")
            handler = "signal" if job.language == "cil" else job.name
            expression = f"test_{handler}({symbol})"
            count += 1
        else:
            declarations.append(f"extern Status {symbol}(Context *, double, double, double *);")
            oracle = tuple(row["expected"])
            if oracle not in vectors:
                values = ", ".join(f"{{{x},{y},{z}}}" for (x, y), z in zip(INPUTS, oracle, strict=True))
                vectors[oracle] = f"vectors_{len(vectors)}"
                declarations.append("static const Vector " + vectors[oracle] + "[] = {" + values + "};")
            expression = f"reference({symbol}, {vectors[oracle]}, {len(INPUTS)})"
            count += len(INPUTS)
            if job.service in {"object_error", "literal_error"} and extra:
                expression += f" | error_boundary({symbol})"
                row["boundary"] = ["negative-zero", "unordered", "allocation-refusal"]
                count += len(row["boundary"])
        driver.append(f"codes[n++] = {expression};")
        names.append(job.label)
    folder.mkdir(exist_ok=True, parents=True)
    merged.verify()
    cases.save_module(folder, "cases", merged)
    text = (managed.HERE / (suite.name + ".c")).read_text(encoding="utf-8")
    if controls:
        text = "#define LUMEN_TEST_CONTROLS 1\n" + text
    if extra:
        text = "#define LUMEN_TEST_BOUNDARIES 1\n" + text
    for path in ("context.h", "reference.h"):
        text = text.replace(f'#include "{path}"', (managed.HERE / path).read_text(encoding="utf-8"))
    text = text.replace('#include "services.h"', "\n".join(headers))
    text = text.replace("/* DECLARATIONS */", "\n".join(declarations))
    text = text.replace("/* LANGUAGE_CASES */", "\n    ".join(driver))
    (folder / "driver.c").write_text(text, encoding="utf-8")
    (folder / "unsupported.json").write_text("[]\n", encoding="utf-8")
    cases.write_manifest(folder, names, ("cases.bc", "driver.c", "unsupported.json"),
                         checks=count, shard=index, parts=parts)


def assemble(folder, suite, **inputs):
    # Never replay a previous successful image after a compiler failure.
    folder.mkdir(parents=True, exist_ok=True)
    for path in [folder, *folder.glob("part-*")]:
        (path / "batch.json").unlink(missing_ok=True)
        for platform in cases.TARGETS:
            (path / platform / "cases.json").unlink(missing_ok=True)
    report, accepted, complete, extra = managed_inputs.collect(folder, suite, **inputs)
    if complete and suite.name == "suspension":
        # The first image also runs cross-language controls. Keep every
        # symbol they call in this image when a suite grows past 60 cases.
        driver = (managed.HERE / "suspension.c").read_text(encoding="utf-8")
        deps = set(re.findall(r"\bpause_\w+", driver))
        if not deps <= {job.symbol for job, _, _ in accepted} or len(deps) + len(suite.checks) > 60:
            raise ValueError("unavailable suspension control dependencies")
        if len(accepted) + len(suite.checks) > 60:
            accepted.sort(key=lambda item: item[0].symbol not in deps)
    groups = list(chunks(accepted, suite.checks if complete else ()))
    # Extra cross-language checks depend on selected programs. Only credit
    # these in a complete group. Always run the remaining individual cases.
    headers = [header for _, header, _ in accepted]
    if extra:
        headers.append(extra[1])
    services = dict.fromkeys(line for h in headers for line in h.splitlines() if line)
    batches = []
    for index, group in enumerate(groups, 1):
        batch = folder if len(groups) == 1 else folder / f"part-{index}"
        publish(batch, suite, group, services, report, complete and index == 1, index, len(groups), extra)
        batches.append(batch)
    (folder / "features.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return batches, bool(batches) and complete


def main(resume=None):
    parser = argparse.ArgumentParser(description=resume.__doc__ if resume else __doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--archive-dir", type=Path)
    if not resume:
        parser.add_argument("--calls", action="store_true", help="test calls and exceptions")
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--lumen", type=Path)
    source.add_argument("--prepared", type=Path, help="root of the downloaded language artifacts")
    parser.add_argument("--language", choices=LANGUAGES, help="compile and validate one frontend without a console")
    parser.add_argument("--build", help="required for preparing or consuming language artifacts")
    parser.add_argument("--sources", type=Path, help="sources created by features.py")
    parser.add_argument("--only", choices=cases.TARGETS, nargs="+", default=cases.TARGETS)
    parser.add_argument("--config", type=Path)
    parser.add_argument("--timeout", type=int, default=150)
    args = parser.parse_args()
    if (args.language or args.prepared) and not args.build:
        parser.error("--build is required with --language or --prepared")
    if bool(args.lumen) != bool(args.sources):
        parser.error("use --sources with --lumen only")
    folder = args.out.resolve()
    suite = profile(getattr(args, "calls", False), resume)
    lumen = args.lumen and args.lumen.resolve()
    sources = args.sources and args.sources.resolve()
    if args.language:
        if not lumen or args.archive_dir:
            parser.error("--language prepares only and requires --lumen")
        return int(not managed_inputs.prepare(folder, lumen, sources, suite, args.language, args.build))
    if args.archive_dir:
        for path in ("reports/summary.json", "tests/index.json"):
            (folder.parent / path).unlink(missing_ok=True)
    batches, complete = assemble(folder, suite, lumen=lumen, sources=sources,
                                 prepared=args.prepared, build=args.build or "local")
    if not batches:
        return 1
    flags = cases.emit_batches(batches, args.only)
    if args.archive_dir:
        import ci
        if args.config:
            flags.extend(["--config", args.config])
        ci.script("ci.py", "--target-dir", folder.parent, "--only", *args.only, "--archive-dir",
                  args.archive_dir, "--timeout", str(args.timeout), *flags)
    return int(not complete)


if __name__ == "__main__":
    sys.exit(main())
