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

STRUCTS = ("JIT/Directed/StructPromote", "JIT/Directed/physicalpromotion", "JIT/opt/Structs")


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


def run(args, mode, app):
    env = os.environ.copy()
    for key in ("LUMEN_VM_JIT", "LUMEN_VM_JIT_LOG", "LUMEN_CIL_DISASM"):
        env.pop(key, None)
    if mode == "coreclr":
        cmd = [args.dotnet, app]
    elif mode == "llvm":
        env["LUMEN_VM_JIT_LOG"] = "1"
        cmd = [args.cli, "--llvm", app]
    else:
        env["LUMEN_VM_JIT"] = mode
        cmd = [args.lumen, f"--timeout={args.timeout * 1000}", app]
    start = time.monotonic()
    with tempfile.TemporaryFile() as output:
        try:
            code = subprocess.run(cmd, cwd=app.parent, env=env, timeout=args.timeout,
                                  stdout=output, stderr=subprocess.STDOUT).returncode
        except subprocess.TimeoutExpired:
            code = "timeout"
        elapsed = round(time.monotonic() - start, 3)
        installs = ""
        if mode == "llvm":
            # Count the entire log, including a message split across chunks.
            output.seek(0)
            marker = b"installed LLVM code"
            tail, installs = b"", 0
            while chunk := output.read(65536):
                chunk = tail + chunk
                installs += chunk.count(marker)
                tail = chunk[1 - len(marker):]
        output.seek(0)
        data = output.read(1601)
        if len(data) > 1600:
            output.seek(-800, os.SEEK_END)
            data = data[:800] + b" ... " + output.read(800)
    return code, elapsed, installs, " ".join(data.decode(errors="replace").split())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path, required=True, help="e.g. artifacts/tests/coreclr/windows.x64.Release")
    parser.add_argument("--pack", type=Path, help="directory with the xUnit assemblies (default artifacts/TargetingPack)")
    parser.add_argument("--lumen", type=Path, help="lumen-cil binary for off, eager and traces")
    parser.add_argument("--cli", type=Path, help="lumen-cli built with cil for llvm")
    parser.add_argument("--dotnet", default="dotnet", help="CoreCLR reference host")
    parser.add_argument("--framework", default="11.0", help="major.minor for runners without a runtimeconfig")
    parser.add_argument("--out", type=Path, required=True, help="CSV file, scratch directories are created alongside")
    parser.add_argument("--tree", action="append", help="test subtree, repeatable (default struct promotion)")
    parser.add_argument("--mode", action="append", choices=["off", "eager", "traces", "llvm"], help="repeatable, default off and eager")
    parser.add_argument("--jobs", type=int, default=2)
    parser.add_argument("--timeout", type=int, default=30, help="wall clock limit in seconds per process")
    args = parser.parse_args()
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
    root = args.artifacts.resolve()
    pack = args.pack or root.parent.parent.parent / "TargetingPack"
    try:
        cases = projects(root, args.tree or STRUCTS)
        args.out.parent.mkdir(parents=True, exist_ok=True)
        work = Path(tempfile.mkdtemp(prefix="runtime-", dir=args.out.parent)).resolve()
        deps = dependencies(root, pack, work)
    except (OSError, ValueError) as err:
        parser.error(str(err))

    def compare(item):
        index, dll = item
        name = dll.relative_to(root).as_posix()
        rows = []
        for mode in ["coreclr", *modes]:
            app = stage(dll, work / f"{index}-{mode}", deps, args.framework)
            rows.append([name, mode, *run(args, mode, app)])
        return rows

    print(f"{len(cases)} standalone projects, work in {work}", flush=True)
    reference = 0
    passed = {mode: 0 for mode in modes}
    with args.out.open("w", newline="", encoding="utf-8") as output, ThreadPoolExecutor(args.jobs) as pool:
        writer = csv.writer(output)
        writer.writerow(["test", "mode", "exit", "seconds", "llvm_methods", "output"])
        for rows in pool.map(compare, enumerate(cases)):
            writer.writerows(rows)
            output.flush()
            if rows[0][2] == 100:
                reference += 1
                for _, mode, code, _, installs, _ in rows[1:]:
                    if code == 100 and (mode != "llvm" or installs):
                        passed[mode] += 1
    print(f"CoreCLR {reference}/{len(cases)} passed")
    for mode, count in passed.items():
        print(f"{mode} {count}/{reference} passed among CoreCLR passes")
    return int(reference != len(cases) or min(passed.values()) != reference)


if __name__ == "__main__":
    raise SystemExit(main())
