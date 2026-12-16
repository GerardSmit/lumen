#!/usr/bin/env python3
"""Run the original dotnet/runtime System.Numerics.Vectors xUnit assembly on Lumen."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import csv
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import xml.etree.ElementTree as ET

SOURCES = Path(__file__).with_name("numerics")


def build(args, work, name, source):
    directory = work / name
    directory.mkdir()
    (directory / "Program.cs").write_text(source, encoding="utf-8")
    project = directory / "Runner.csproj"
    shutil.copyfile(SOURCES / project.name, project)
    subprocess.run([args.dotnet, "build", project, "-c", "Release", "-o", directory / "out",
                    "--nologo", "-v:q", "-p:TestDir=" + str(args.assembly.parent),
                    "-p:TargetFramework=" + args.tfm],
                   cwd=directory, check=True, timeout=180)
    return directory / "out" / "Runner.dll"


def discover(args, work):
    program = build(args, work, "discover", (SOURCES / "Discover.cs").read_text(encoding="utf-8"))
    manifest = work / "calls.tsv"
    subprocess.run([args.dotnet, program, manifest], cwd=work, timeout=120, check=True)
    with manifest.open(encoding="utf-8-sig") as src:
        rows = list(csv.reader(src, delimiter="\t"))
    if not rows:
        raise ValueError("no xUnit test rows discovered")
    if args.xunit_console:
        report = work / "xunit.xml"
        subprocess.run([args.dotnet, "exec", "--runtimeconfig", program.with_suffix(".runtimeconfig.json"),
                        args.xunit_console.resolve(), args.assembly, "-parallel", "none", "-noappdomain",
                        "-noshadow", "-xml", report], cwd=work, check=True, timeout=600)
        expected = Counter((t.get("type"), t.get("method")) for t in ET.parse(report).iter("test")
                           if t.get("result") == "Pass")
        if expected != Counter((row[0], row[1]) for row in rows):
            raise ValueError("discovery disagrees with xUnit, check calls.tsv and xunit.xml")
    dll = build(args, work, "run", driver(rows))
    if args.invariant_names:
        config = dll.with_suffix(".runtimeconfig.json")
        settings = json.loads(config.read_text(encoding="utf-8-sig"))
        props = settings["runtimeOptions"].setdefault("configProperties", {})
        props["System.Globalization.Invariant"] = True
        props["System.Globalization.PredefinedCulturesOnly"] = False
        config.write_text(json.dumps(settings, indent=2), encoding="utf-8")
    return rows, dll


def driver(rows):
    # Split the dispatcher so the generated code does not test the IL size
    # limit. Each case constructs the same fresh, stateless fixture as xUnit.
    lines = ['using System;', 'class Runner {',
        '    static int Main(string[] args) {',
        '        int start = int.Parse(args[0]), end = int.Parse(args[1]);',
        '        for (int id = start; id < end; ++id) {',
        '            Console.WriteLine("BEGIN " + id);',
        '            try {',
        '                switch (id / 256) {']
    for i in range(0, len(rows), 256):
        lines.append(f'                    case {i//256}: Group{i//256}(id); break;')
    lines += ['                    default: return 2;',
        '                }',
        '                Console.WriteLine("PASS");',
        '            } catch (Exception ex) {',
        '                Console.WriteLine("FAIL " + ex.GetType().FullName + " " + ex.Message);',
        '            }',
        '        }',
        '        return 0;',
        '    }']
    for i in range(0, len(rows), 256):
        lines.append(f'    static void Group{i//256}(int id) {{')
        lines.append('        switch(id / 16) {')
        for j in range(i, min(i + 256, len(rows)), 16):
            lines.append(f'            case {j//16}: Run{j//16}(id); break;')
        lines += ['            default: throw new ArgumentOutOfRangeException();', '        }', '    }']
    for i in range(0, len(rows), 16):
        lines.append(f'    static void Run{i//16}(int id) {{')
        lines.append('        switch(id) {')
        for index, row in enumerate(rows[i:i+16], i):
            lines.append(f'            case {index}: {row[3]} break;')
        lines += ['            default: throw new ArgumentOutOfRangeException();', '        }','    }']
    return '\n'.join([*lines, '}'])


def run_range(exe, dll, start, end, mode, timeout, rows):
    """Retry the remainder in a fresh process after a VM error or crash."""
    env = os.environ.copy()
    for key in ("LUMEN_VM_JIT", "LUMEN_VM_JIT_LOG", "LUMEN_CIL_DISASM"):
        env.pop(key, None)
    if mode == "llvm":
        env["LUMEN_VM_JIT_LOG"] = "1"
    elif mode != "coreclr":
        env["LUMEN_VM_JIT"] = mode
    results = []
    while start < end:
        extra = [] if mode == "coreclr" else [f"--timeout={timeout * 1000}"]
        if mode == "llvm":
            extra.insert(0, "--llvm")
        cmd = [exe, *extra, dll, str(start), str(end)]
        try:
            run = subprocess.run(cmd, cwd=dll.parent, env=env, timeout=timeout + 10,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            output, errlog, code = run.stdout, run.stderr, run.returncode
        except subprocess.TimeoutExpired as err:
            output, errlog, code = err.stdout or b"", err.stderr or b"", "timeout"
        # Check the entry for this exact fixture and test method. Installing
        # the generated dispatcher or an xUnit assertion alone does not count.
        errlines = errlog.decode(errors="replace").splitlines()
        installed = {line.removeprefix("[vm-jit] ").removesuffix(": installed LLVM code")
                     for line in errlines if line.startswith("[vm-jit] ") and line.endswith(": installed LLVM code")}
        pending = False
        log = [line[:900] for line in errlines[-4:]]
        for line in output.decode(errors="replace").splitlines():
            if line == f"BEGIN {start}" and not pending:
                pending = True
                log = [line[:900] for line in errlines[-4:]]
            elif pending and (line == "PASS" or line.startswith("FAIL ")):
                entry = "::".join(rows[start][:2])
                native = int(entry in installed) if mode == "llvm" else ""
                results.append((start, mode, line[:4], line[5:][:900], native))
                start += 1
                pending = False
            else:
                log.append(line[:900])
        if start == end and code != 0:
            raise RuntimeError(f"{mode} exited {code} after its last case: {log[-2:]}")
        if start < end:
            if not pending or code == 0:
                raise RuntimeError(f"{mode} stopped before reporting case {start}, exit {code}: {log[-2:]}")
            results.append((start, mode, str(code), " ".join(log)[:900], ""))
            start += 1
    return results

def chunks(rows, fixture, batch):
    index = 0
    while index < len(rows):
        name = rows[index][0]
        end = index + 1
        while end < len(rows) and rows[end][0] == name and end - index < batch:
            end += 1
        if not fixture or name.split(".")[-1] in fixture:
            yield index, end
        index = end


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--assembly", required=True, type=Path, help="built System.Numerics.Vectors.Tests.dll")
    parser.add_argument("--lumen", type=Path, help="lumen-cil executable for off, eager and traces")
    parser.add_argument("--cli", type=Path, help="lumen-cli built with cil for hosted LLVM")
    parser.add_argument("--xunit-console", type=Path, help="verify the row counts with xunit.console.dll")
    parser.add_argument("--dotnet", default="dotnet", help="reference host and SDK")
    parser.add_argument("--mode", action="append", choices=["off", "eager", "traces", "llvm"], help="repeatable")
    parser.add_argument("--fixture", action="append", help="e.g. Vector3Tests, repeatable")
    parser.add_argument("--out", required=True, type=Path, help="CSV results, build directory created alongside")
    parser.add_argument("--invariant-names", action="store_true",
                        help="allow named cultures with invariant data in both hosts")
    parser.add_argument("--jobs", type=int, default=2)
    parser.add_argument("--batch", type=int, default=128, help="maximum number of rows per test process")
    parser.add_argument("--timeout", type=int, default=300, help="seconds per test process")
    args = parser.parse_args()
    modes = list(dict.fromkeys(args.mode or ["off", "eager"]))
    if min(args.jobs, args.batch, args.timeout) < 1:
        parser.error("--jobs, --batch and --timeout must be positive")
    args.assembly = args.assembly.resolve()
    for mode in modes:
        tool = "cli" if mode == "llvm" else "lumen"
        exe = getattr(args, tool)
        if not exe or not exe.is_file():
            parser.error(f"--{tool} must point to a binary for {mode}")
        setattr(args, tool, exe.resolve())
    if not args.assembly.is_file() or not shutil.which(args.dotnet):
        parser.error("check --assembly and --dotnet")
    if args.assembly.name != "System.Numerics.Vectors.Tests.dll":
        parser.error("--assembly should be System.Numerics.Vectors.Tests.dll")
    args.dotnet = Path(shutil.which(args.dotnet)).resolve()
    config = args.assembly.with_suffix(".runtimeconfig.json")
    args.tfm = json.loads(config.read_text(encoding="utf-8-sig"))["runtimeOptions"]["tfm"]
    args.out.parent.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="numerics-", dir=args.out.parent)).resolve()
    print(f"Numerics test work in {work}", flush=True)
    rows, dll = discover(args, work)
    missing = set(args.fixture or []) - {row[0].split(".")[-1] for row in rows}
    if missing:
        parser.error(f"unknown fixture(s): {', '.join(sorted(missing))}")
    batches = list(chunks(rows, args.fixture, args.batch))
    total = sum(end - start for start, end in batches)
    print(f"Testing {total} of {len(rows)} xUnit rows", flush=True)

    def test(batch):
        start, end = batch
        results = run_range(args.dotnet, dll, start, end, "coreclr", args.timeout, rows)
        for mode in modes:
            exe = args.cli if mode == "llvm" else args.lumen
            results.extend(run_range(exe, dll, start, end, mode, args.timeout, rows))
        return results

    reference = set()
    passed = Counter()
    native_entries = set()
    tested = set()
    with args.out.open("w", newline="", encoding="utf-8") as f, ThreadPoolExecutor(args.jobs) as pool:
        out = csv.writer(f)
        out.writerow(["id", "fixture", "method", "row", "mode", "result", "failure", "llvm_entry_installed"])
        for results in pool.map(test, batches):
            for i, mode, status, diag, native in results:
                out.writerow([i, *rows[i][:3], mode, status, diag, native])
                if mode == "llvm":
                    tested.add(tuple(rows[i][:2]))
                    if native:
                        native_entries.add(tuple(rows[i][:2]))
                if status == "PASS":
                    if mode == "coreclr":
                        reference.add(i)
                    elif i in reference and (mode != "llvm" or native):
                        passed[mode] += 1
            f.flush()
    print(f"CoreCLR {len(reference)}/{total} passed")
    for mode in modes:
        print(f"{mode} {passed[mode]}/{len(reference)} passed among CoreCLR passes")
    if "llvm" in modes:
        print(f"LLVM installed {len(native_entries)}/{len(tested)} distinct test entry methods")
    return int(len(reference) != total or any(passed[m] != total for m in modes))


if __name__ == "__main__":
    raise SystemExit(main())
