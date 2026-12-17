#!/usr/bin/env python3
"""Compare standalone dotnet/runtime test assemblies on CoreCLR and Lumen."""

import argparse
import csv
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor

# Keep separate counts of installation and actual execution. One VM entry
# may execute many native callees before returning to the interpreter.
LLVM_METRICS = ("vm_entries", "completed", "resumed", "guard_failures", "exceptions", "suspended",
                "unmatched", "unavailable", "numeric_sites", "numeric_attempts", "numeric_calls", "numeric_fallbacks", "tail_calls")

def llvm_stats(stderr):
    """Parse only the final VM summary, with an empty result for a killed process."""
    stats = {}
    _, found, tail = stderr.rpartition(b"[llvm-stats] ")
    if found:
        for pair in tail.partition(b"\n")[0].split():
            key, _, value = pair.partition(b"=")
            if value.isdigit():
                stats[key.decode("ascii", "replace")] = int(value)
    return stats


# Suites are marker directories relative to the upstream artifacts root.
# Fail on missing trees instead of silently reducing coverage.
SUITES = {
    "structs": ("JIT/Directed/StructPromote", "JIT/Directed/physicalpromotion", "JIT/opt/Structs"),
    "value-types": (
        "JIT/CodeGenBringUpTests", "JIT/IL_Conformance", "JIT/Generics", "JIT/opt", "JIT/SIMD",
        *(f"JIT/Directed/{name}" for name in (
            "aliasing_retbuf", "CheckedCtor", "compare", "ConstantFolding", "Convert", "gettypetypeof",
            "nullabletypes", "physicalpromotion", "PrimitiveABI", "refbyref", "StructABI", "StructPromote",
            "VectorABI", "zeroinit",
        )),
        *(f"JIT/Methodical/{name}" for name in ("Boxing", "explicit", "refany", "VT", "xxblk", "xxobj")),
    ),
    "runtime-extra": (
        "reflection", "baseservices/compilerservices", "baseservices/multidimmarray", "baseservices/finalization",
        "JIT/Intrinsics", "JIT/Math",
        *(f"JIT/Directed/{name}" for name in (
            "StrAccess", "Arrays", "jmp", "localloc", "tailcall", "TypedReference", "newarr", "array-il", "lifetime",
        )),
        *(f"JIT/Methodical/{name}" for name in (
            "ELEMENT_TYPE_IU", "stringintern", "ldtoken", "nonvirtualcall", "cctor", "Arrays", "NaN",
            "localloc", "delegate", "FPtrunc", "int64", "Invoke", "casts", "tailcall", "tailcall_v4",
        )),
    ),
}


def covered(mode, code, installs, entries):
    """Treat a completed LLVM run without execution evidence as uncovered."""
    return str(code) == "100" and (mode != "llvm" or (int(installs or 0) > 0 and int(entries or 0) > 0))



def projects(root, trees):
    """Use the runtime's own project markers, including CPU-prefixed assembly names."""
    found = set()
    for tree in trees:
        directory = (root / tree).resolve()
        if not directory.is_relative_to(root) or not directory.is_dir():
            raise ValueError(f"missing test tree under {root}: {tree}")
        markers = list(directory.rglob("*.StandaloneTestRunner"))
        if not markers:
            raise ValueError(f"no standalone test runners in {tree}")
        for marker in markers:
            dll = marker.with_suffix(".dll")
            if not dll.is_file():
                matches = list(marker.parent.glob(f"*_{marker.stem}.dll"))
                if len(matches) != 1:
                    raise ValueError(f"missing or ambiguous test DLL for {marker}")
                dll = matches[0]
            found.add(dll)
    return sorted(found)


def dependencies(root, pack, work):
    # The upstream overlay supplies these to the generated Main wrappers.
    # Hard link only our own copies so test runs cannot modify the checkout.
    work.mkdir()
    libs = root / "Common" / "CoreCLRTestLibrary" / "CoreCLRTestLibrary"
    library = libs / "TestLibrary.dll"
    if not library.is_file():
        library = pack / "TestLibrary.dll"
    files = [library, pack / "xunit.assert.dll", pack / "xunit.core.dll"]
    files.extend(pack.glob("xunit.abstractions.dll"))
    files.extend(pack.glob("Microsoft.DotNet.XUnitExtensions.dll"))
    files.extend(pack.glob("Newtonsoft.Json.dll"))
    copies = []
    for src in files:
        dest = work / src.name
        shutil.copyfile(src, dest)
        copies.append(dest)
    return copies


def stage(dll, folder, deps, version):
    folder.mkdir()
    for src in dll.parent.iterdir():
        if src.is_file() and src.suffix in (".dll", ".json"):
            shutil.copyfile(src, folder / src.name)
    for src in deps:
        dest = folder / src.name
        if not dest.exists():
            try:
                dest.hardlink_to(src)
            except OSError:
                shutil.copyfile(src, dest)
    app = folder / dll.name
    config = app.with_suffix(".runtimeconfig.json")
    if not config.exists():
        framework = {"name": "Microsoft.NETCore.App", "version": version + ".0"}
        config.write_text(json.dumps({"runtimeOptions": {
            "tfm": "net" + version, "framework": framework,
        }}), encoding="utf-8")
    return app


def selection(root, report, failed_only):
    """Reuse the project set of a previous run. Always rerun the reference."""
    rows = {}
    with report.open(encoding="utf-8-sig", newline="") as stream:
        for row in csv.DictReader(stream):
            dll = (root / row["test"]).resolve()
            if not dll.is_relative_to(root) or dll.suffix.lower() != ".dll" or not dll.is_file():
                raise ValueError(f"invalid project in {report}: {row['test']}")
            rows.setdefault(dll, {})[row["mode"]] = row
    if not rows:
        raise ValueError(f"no projects in {report}")

    def failed(row):
        return not covered(row["mode"], row["exit"], row.get("llvm_methods"), row.get("llvm_vm_entries"))

    return [dll for dll, modes in rows.items() if not failed_only or
            ("coreclr" in modes and not failed(modes["coreclr"]) and any(map(failed, modes.values())))]


def work_directory(args, prefix):
    """Keep inputs isolated even when the reports live on a different volume."""
    args.out.parent.mkdir(parents=True, exist_ok=True)
    directory = args.scratch or args.out.parent
    directory.mkdir(parents=True, exist_ok=True)
    return Path(tempfile.mkdtemp(prefix=prefix, dir=directory)).resolve()


def runner(args, mode, limit, *, trace=False):
    """Each test starts with its requested VM mode regardless of the parent shell."""
    env = os.environ.copy()
    for key in ("LUMEN_VM_JIT", "LUMEN_VM_JIT_LOG", "LUMEN_CIL_DISASM", "LUMEN_LLVM_STATS"):
        env.pop(key, None)
    if mode == "coreclr":
        return [args.dotnet], env
    timeout = f"--timeout={limit * 1000}"
    if mode == "llvm":
        if trace:
            env["LUMEN_VM_JIT_LOG"] = "1"
        return [args.cli, "--llvm", "--llvm-stats", timeout], env
    env["LUMEN_VM_JIT"] = mode
    return [args.lumen, timeout], env


def run(args, mode, app, limit):
    cmd, env = runner(args, mode, limit)
    cmd.append(app)
    start = time.monotonic()
    with tempfile.TemporaryFile() as output:
        try:
            code = subprocess.run(cmd, cwd=app.parent, env=env, timeout=limit,
                                  stdout=output, stderr=subprocess.STDOUT).returncode
        except subprocess.TimeoutExpired:
            code = "timeout"
        elapsed = round(time.monotonic() - start, 3)
        stats = {}
        if mode == "llvm":
            # The CLI writes counters on the VM thread immediately before
            # exit. A killed or timed-out process has no complete interval.
            end = output.seek(0, os.SEEK_END)
            output.seek(max(0, end - 16384))
            stats = llvm_stats(output.read())
        output.seek(0)
        data = output.read(1601)
        if len(data) > 1600:
            output.seek(-800, os.SEEK_END)
            data = data[:800] + b" ... " + output.read(800)
    return (code, elapsed, stats.get("installed", ""), " ".join(data.decode(errors="replace").split()),
            *(stats.get(key, "") for key in LLVM_METRICS))


def runner_arguments(parser, timeout):
    parser.add_argument("--lumen", type=Path, help="lumen-cil binary for off, eager and traces")
    parser.add_argument("--cli", type=Path, help="lumen-cli built with cil,llvm for hosted LLVM")
    parser.add_argument("--dotnet", default="dotnet", help="CoreCLR reference host")
    parser.add_argument("--out", type=Path, required=True, help="CSV file")
    parser.add_argument("--scratch", type=Path, help="parent of the isolated work directory (default beside the CSV)")
    parser.add_argument("--mode", action="append", choices=["off", "eager", "traces", "llvm"], help="repeatable, default off and eager")
    parser.add_argument("--jobs", type=int, default=1)
    parser.add_argument("--timeout", type=int, default=timeout, help="wall clock limit in seconds per process")


def resolve_runners(parser, args):
    modes = list(dict.fromkeys(args.mode or ["off", "eager"]))
    if min(args.timeout, args.jobs) < 1:
        parser.error("--jobs and --timeout must be positive")
    for mode in modes:
        tool = "cli" if mode == "llvm" else "lumen"
        exe = getattr(args, tool)
        if not exe or not exe.is_file():
            parser.error(f"--{tool} must point to a binary for {mode}")
        setattr(args, tool, exe.resolve())
    host = shutil.which(args.dotnet)
    if not host:
        parser.error(f"CoreCLR host not found: {args.dotnet}")
    args.dotnet = Path(host).resolve()
    return modes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    runner_arguments(parser, timeout=30)
    parser.add_argument("--artifacts", type=Path, required=True, help="e.g. artifacts/tests/coreclr/windows.x64.Release")
    parser.add_argument("--pack", type=Path, help="directory with the xUnit assemblies (default artifacts/TargetingPack)")
    parser.add_argument("--framework", default="11.0", help="major.minor for runners without a runtimeconfig")
    parser.add_argument("--suite", action="append", choices=SUITES, help="named upstream selection, repeatable (default structs)")
    parser.add_argument("--tree", action="append", help="additional upstream subtree, repeatable")
    parser.add_argument("--selection", type=Path, help="repeat the project set in a previous runtime.py CSV")
    parser.add_argument("--failed-only", action="store_true", help="repeat only failures among CoreCLR passes in --selection")
    parser.add_argument("--slow-timeout", type=int, help="limit for Lumen when a passing reference takes at least one second")
    args = parser.parse_args()
    if args.selection and (args.tree or args.suite):
        parser.error("--selection cannot be combined with --tree or --suite")
    if args.failed_only and not args.selection:
        parser.error("--failed-only requires --selection")
    if args.slow_timeout is not None and args.slow_timeout < args.timeout:
        parser.error("--slow-timeout must be at least --timeout")
    modes = resolve_runners(parser, args)
    root = args.artifacts.resolve()
    pack = args.pack or root.parent.parent.parent / "TargetingPack"
    try:
        trees = [tree for name in args.suite or [] for tree in SUITES[name]]
        trees.extend(args.tree or [])
        cases = (selection(root, args.selection, args.failed_only) if args.selection
                 else projects(root, trees or SUITES["structs"]))
        if not cases:
            parser.error("no projects match this selection")
        work = work_directory(args, "runtime-")
        # A large run can exceed the filesystem's per-file hard link limit.
        # Share the read-only overlay within bounded groups. Otherwise the
        # fallback copies every dependency into thousands of directories.
        per_group = 1000 // (len(modes) + 1)
        overlays = [dependencies(root, pack, work / f"dependencies-{start}")
                    for start in range(0, len(cases), per_group)]
    except (OSError, KeyError, ValueError) as err:
        parser.error(str(err))

    def compare(item):
        index, dll = item
        name = dll.relative_to(root).as_posix()
        deps = overlays[index // per_group]
        rows = []
        limit = args.timeout
        for mode in ["coreclr", *modes]:
            app = stage(dll, work / f"{index}-{mode}", deps, args.framework)
            result = run(args, mode, app, limit)
            rows.append([name, mode, *result, limit])
            if mode == "coreclr" and result[0] == 100 and result[1] >= 1.0 and args.slow_timeout:
                limit = args.slow_timeout
        return rows

    print(f"{len(cases)} standalone projects, work in {work}", flush=True)
    reference = 0
    passed = {mode: 0 for mode in modes}
    missing_evidence = 0
    with args.out.open("w", newline="", encoding="utf-8") as output, ThreadPoolExecutor(args.jobs) as pool:
        writer = csv.writer(output)
        writer.writerow(["test", "mode", "exit", "seconds", "llvm_methods", "output",
                         *("llvm_" + name for name in LLVM_METRICS), "limit_seconds"])
        for rows in pool.map(compare, enumerate(cases)):
            writer.writerows(rows)
            output.flush()
            if rows[0][2] == 100:
                reference += 1
                for _, mode, code, _, installs, _, entries, *_ in rows[1:]:
                    if covered(mode, code, installs, entries):
                        passed[mode] += 1
                    elif mode == "llvm" and code == 100:
                        missing_evidence += 1
    print(f"CoreCLR {reference}/{len(cases)} passed")
    for mode, count in passed.items():
        print(f"{mode} {count}/{reference} passed among CoreCLR passes")
    if missing_evidence:
        print(f"llvm {missing_evidence} additional successful exits without installation and entry evidence")
    return int(reference != len(cases) or min(passed.values()) != reference)


if __name__ == "__main__":
    raise SystemExit(main())
