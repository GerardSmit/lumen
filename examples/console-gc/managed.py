"""Exercise the private managed C ABI on DS and big-endian GameCube.

Generated programs use a real CIL assembly. The CPU controls compare the
same arithmetic in isolated links and inject one failure at a time. The
SDK images use the ordinary console test harness and its native arena.
"""
import argparse
import json
from pathlib import Path
import shutil
import statistics
import subprocess

import cases
from feature_sources import EXPECTED, INPUTS, LANGUAGES

HERE = Path(__file__).resolve().parent / "managed"
CHECKS = ("reference", "sum", "collection", "partial-initialization", "index", "upper-bound",
          "negative-index", "refusal", "recovery", "close", "empty", "no-leak")
MODES = ("none", "size")
REQUIRED = {"lumen_v1_array_new_f64", "lumen_v1_array_get_f64", "lumen_v1_array_set_f64",
            "lumen_v1_borrow_slot", "lumen_v1_release", "lumen_v1_poll"}


def validate(report):
    """Check service reachability per export before and after module linking."""
    exports = report["exports"]
    if ([e["symbol"] for e in exports] != ["array_sum", "array_observed", "array_indexed"]
            or set(report["imports"]) != REQUIRED | {"lumen_v1_observe"}):
        raise ValueError(f"unexpected managed imports or exports: {report}")
    for e in exports:
        params = ["LumenContext*", "F64", "F64"]
        if e["symbol"] == "array_indexed":
            params.append("I32")
        required = REQUIRED | ({"lumen_v1_observe"} if e["symbol"] == "array_observed" else set())
        if set(e["requires"]) != required or e["result"] != "I32" or e["params"] != [*params, "F64*"]:
            raise ValueError(f"incorrect managed ABI or helper set: {e}")


def header(report, expected=("aot-managed", "aot-array", "aot-observe")):
    abi = report["managed"]
    services = abi["services"]
    if (abi["abi"] != 1 or len(services) != len(report["imports"])
            or {s["symbol"] for s in services} != set(report["imports"])
            or set(abi["features"]) != set(expected)):
        raise ValueError(f"unsupported or incomplete managed contract: {abi}")
    names = []
    for group in ("statuses", "errors", "indexing", "units", "signatures", "suspension"):
        names.extend(f"{key} = {value}" for key, value in abi.get(group, {}).items())
    return "\n".join([*(s["declaration"] for s in services), "enum { " + ", ".join(names) + " };", ""])


def compile_program(folder, lumen, dll, mode, name, entries, *, reject=None):
    exports = [{"source": str(dll), **entry} for entry in entries]
    return cases.compile_program(folder, lumen, mode, name, exports, reject=reject)


def reject_managed(folder, lumen, source, name, reason, *, entry="probe", text=None):
    if text is not None:
        source = folder / (name + source.suffix)
        source.write_text(text, encoding="utf-8")
    compile_program(folder, lumen, source, "size", name,
                    [dict(entry=entry, symbol="negative", managed=True, params=["f64", "f64"])],
                    reject=reason)


def reject_edit(folder, lumen, source, name, old, new, reason):
    original = source.read_text(encoding="utf-8")
    if original.count(old) != 1 or old == new:
        raise ValueError(f"{name} no longer mutates the positive example")
    reject_managed(folder, lumen, source, name, reason, text=original.replace(old, new))


def rejection_group(folder, lumen, assembly, sources, methods, changes, *, language=None):
    """Report each diagnostic mismatch even when an earlier witness fails."""
    errors = []

    def verify(check, *args, **kwargs):
        try:
            check(folder, lumen, *args, **kwargs)
        except (ValueError, RuntimeError, subprocess.TimeoutExpired) as error:
            errors.append(str(error))

    if language in (None, "cil"):
        for entry, reason in methods:
            verify(reject_managed, assembly, entry, reason, entry=entry)
    for filename, test, old, new, reason in changes:
        if not language or filename.endswith("." + LANGUAGES[language]):
            verify(reject_edit, sources / filename, test, old, new, reason)
    if errors:
        raise ValueError("\n".join(errors))


def prepare(folder, lumen, dll, mode):
    folder.mkdir(parents=True, exist_ok=True)
    entries = [
        dict(symbol="array_sum", entry="arrays", managed=True),
        dict(symbol="array_observed", entry="arrays", managed=True, observe=True),
        dict(symbol="array_indexed", entry="indexed", managed=True),
    ]
    report = compile_program(folder, lumen, dll, mode, "cases", entries)
    validate(report)
    services = header(report)
    (folder / "services.h").write_text(services, encoding="utf-8")
    scalar = compile_program(folder, lumen, dll, mode, "scalar", [dict(symbol="scalar_sum", entry="sum")])
    if scalar["imports"] or scalar["exports"][0]["result"] != "F64":
        raise ValueError("the matched scalar control is no longer independent")
    if mode == "size":
        compile_program(folder, lumen, dll, mode, "non_double",
                        [dict(symbol="wrong", entry="wrong_array", managed=True)],
                        reject="System.Double[]")
        compile_program(folder, lumen, dll, mode, "no_context",
                        [dict(symbol="wrong", entry="arrays", observe=True)],
                        reject="invalid managed options")
    # Include the exact declarations in the artifact hash.
    driver = (HERE / "driver.c").read_text(encoding="utf-8")
    driver = driver.replace('#include "private.h"', (HERE / "private.h").read_text(encoding="utf-8"))
    driver = driver.replace('#include "context.h"', (HERE / "context.h").read_text(encoding="utf-8"))
    driver = driver.replace('#include "services.h"', services)
    vectors = ",\n".join(f"    {{{x}, {y}, {z}}}" for (x, y), z in zip(INPUTS, EXPECTED["arrays"], strict=True))
    driver = driver.replace("/* HOSTED_VECTORS */", vectors)
    (folder / "driver.c").write_text(driver, encoding="utf-8")
    (folder / "unsupported.json").write_text("[]\n", encoding="utf-8")
    cases.write_manifest(folder, [f"managed/{mode}/{name}" for name in CHECKS],
                         ("cases.bc", "driver.c", "unsupported.json"), checks=len(CHECKS),
                         shard=MODES.index(mode) + 1, parts=len(MODES))


def cpu(folder, platform, archive, mode):
    import baseline
    import check
    import native
    from negative_control import check_minimal_image

    target = check.TARGETS[platform]
    lib = archive / target.rust / "release" / "liblumen_console_gc.a"
    out = folder / platform
    linker = shutil.which("ld.lld") or shutil.which("ld.lld.exe")
    if not linker or not lib.exists():
        raise ValueError(f"need ld.lld and the archive built with --managed ({lib})")
    scalar = out / "scalar.o"
    check.emit_object(target, folder / "scalar.bc", scalar)
    obj = out / "cases.o"
    imports = {s for s in native.undefined(obj) if s.startswith("lumen_v1_")}
    if imports != REQUIRED | {"lumen_v1_observe"}:
        raise ValueError(f"lost native managed calls: {imports}")
    data = {"platform": platform, "optimization": mode, "timing": "Unicorn host wall clock, not device time"}
    for kind, source, program in (("scalar", "scalar", scalar), ("managed", "measure", obj)):
        driver = out / (kind + "-driver.o")
        check.client_object(target, driver, source=HERE / (source + ".c"), extra=("-I", folder))
        elf = out / (kind + ".elf")
        probe = check.link_probe(target, linker, elf, kind + "_measure", 0, driver, program, lib, link_map=True)
        sizes = baseline.sections(elf)
        if sizes["byte_order"] != {"ds": "little", "gc": "big"}[platform]:
            raise ValueError(f"unexpected byte order for {platform}")
        watched = REQUIRED if kind == "managed" else set()
        result = check.check(target, probe, trace=watched)
        if watched:
            check_minimal_image(elf, REQUIRED | {"lumen_v1_context_new", "lumen_v1_context_close", "lumen_v1_take_error"})
            events = result["call_trace"]
            result["calls"] = {name: events.count(name) for name in sorted(watched)}
            if (events[:2] != ["lumen_v1_array_new_f64", "lumen_v1_borrow_slot"]
                    or events[-2:] != ["lumen_v1_release", "lumen_v1_poll"]
                    or events.count("lumen_v1_array_set_f64") != 3
                    or events.count("lumen_v1_array_get_f64") < 3
                    or events.count("lumen_v1_release") != 1):
                raise ValueError(f"unexpected managed ownership trace: {events}")
        count = result["allocation_requests"]
        if kind == "scalar":
            check_minimal_image(elf)
            if count:
                raise ValueError("the scalar reference unexpectedly allocates")
        elif count < 2 or not result["peak_requested"]:
            raise ValueError(f"missing startup or slab allocation: {result}")
        for fail in range(1, count + 1):
            check.check(target, probe, fail, refusal_status=1)
        samples = [check.check(target, probe, measure=True)["emulation_host_ns"] for _ in range(5)]
        result.update(oom_sites_verified=count, median_host_ns=statistics.median(samples),
                      samples_host_ns=samples, linked=sizes)
        data[kind] = result
    data["delta"] = {name: data["managed"]["linked"]["sizes"][name] - data["scalar"]["linked"]["sizes"][name]
                     for name in ("text", "data", "bss")}
    (out / "measurement.json").write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
    return data


def compare(before, after):
    for key in ("call_trace", "oom_sites_verified", "allocation_requests"):
        if before["managed"][key] != after["managed"][key]:
            raise ValueError(f"optimization changed {key} for {after['platform']}")


def print_result(platform, mode, data):
    print(platform, mode, "managed minus scalar", data["delta"], "bytes,",
          data["managed"]["oom_sites_verified"], "allocation refusals verified", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--archive-dir", type=Path, required=True)
    parser.add_argument("--assembly", type=Path, required=True, help="Probes.dll built by features.py")
    parser.add_argument("--lumen", type=Path, required=True)
    parser.add_argument("--only", choices=("ds", "gc"), nargs="+", default=["ds", "gc"])
    args = parser.parse_args()
    controls = {}
    for mode in MODES:
        folder = args.out.resolve() / mode
        prepare(folder, args.lumen.resolve(), args.assembly.resolve(), mode)
        for platform in args.only:
            cases.emit(folder, platform, optimize=mode != "none")
            data = cpu(folder, platform, args.archive_dir.resolve(), mode)
            if platform in controls:
                compare(controls[platform], data)
            controls[platform] = data
            print_result(platform, mode, data)


if __name__ == "__main__":
    main()
