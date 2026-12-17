#!/usr/bin/env python3
"""Run a dotnet/runtime xUnit test assembly such as Vectors or Unsafe on Lumen."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import csv
from contextlib import nullcontext
import json
from pathlib import Path
import shutil
import subprocess
import xml.etree.ElementTree as ET

from runtime import LLVM_METRICS, llvm_stats, resolve_runners, runner, runner_arguments, work_directory

SOURCES = Path(__file__).with_name("numerics")


def build(args, work, name, source):
    directory = work / name
    directory.mkdir()
    (directory / "Program.cs").write_text(source, encoding="utf-8")
    project = directory / "Runner.csproj"
    shutil.copyfile(SOURCES / project.name, project)
    subprocess.run([args.dotnet, "build", project, "-c", "Release", "-o", directory / "out",
                    "--nologo", "-v:q", "-m:2", "-p:TestDir=" + str(args.assembly.parent),
                    "-p:TestAssembly=" + str(args.assembly), "-p:TargetFramework=" + args.tfm],
                   cwd=directory, check=True, timeout=180)
    return directory / "out" / "Runner.dll"


def discover(args, work):
    program = build(args, work, "discover", (SOURCES / "Discover.cs").read_text(encoding="utf-8"))
    manifest = work / "calls.tsv"
    subprocess.run([args.dotnet, program, manifest, args.assembly], cwd=work, timeout=120, check=True)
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


def run_range(args, dll, start, end, mode, rows, summaries):
    """Retry the remainder in a fresh process after a VM error or crash."""
    base, env = runner(args, mode, args.timeout, trace=True)
    results = []
    while start < end:
        cmd = [*base, dll, str(start), str(end)]
        try:
            run = subprocess.run(cmd, cwd=dll.parent, env=env, timeout=args.timeout + 10,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            output, errlog, code = run.stdout, run.stderr, run.returncode
        except subprocess.TimeoutExpired as err:
            output, errlog, code = err.stdout or b"", err.stderr or b"", "timeout"
        # Check the entry for this exact fixture and test method. Installing
        # the generated dispatcher or an xUnit assertion alone does not count.
        errlines = errlog.decode(errors="replace").splitlines()
        def methods(event):
            suffix = f": {event} LLVM code"
            return {line.removeprefix("[vm-jit] ").removesuffix(suffix)
                    for line in errlines if line.startswith("[vm-jit] ") and line.endswith(suffix)}

        installed = methods("installed")
        entered = methods("entered")
        summary = llvm_stats(errlog) if mode == "llvm" else {}
        transfers = summary.get("vm_entries", 0)
        first = start
        pending = False
        log = [line[:900] for line in errlines[-4:]]
        for line in output.decode(errors="replace").splitlines():
            if line == f"BEGIN {start}" and not pending:
                pending = True
                log = [line[:900] for line in errlines[-4:]]
            elif pending and (line == "PASS" or line.startswith("FAIL ")):
                entry = "::".join(rows[start][:2])
                native = int(entry in installed) if mode == "llvm" else ""
                observed = int(entry in entered) if mode == "llvm" else ""
                results.append((start, mode, line[:4], line[5:][:900], native, observed, transfers))
                start += 1
                pending = False
            else:
                log.append(line[:900])
        if mode == "llvm":
            summaries.append([first, start, code, summary.get("installed", ""),
                              *(summary.get(name, "") for name in LLVM_METRICS)])
        if start == end and code != 0:
            raise RuntimeError(f"{mode} exited {code} after its last case: {log[-2:]}")
        if start < end:
            if not pending or code == 0:
                raise RuntimeError(f"{mode} stopped before reporting case {start}, exit {code}: {log[-2:]}")
            results.append((start, mode, str(code), " ".join(log)[:900], "", "", transfers))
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
    runner_arguments(parser, timeout=300)
    parser.add_argument("--assembly", required=True, type=Path,
                        help="upstream xUnit DLL with public synchronous tests, e.g. System.Numerics.Vectors.Tests.dll")
    parser.add_argument("--xunit-console", type=Path, help="verify the row counts with xunit.console.dll")
    parser.add_argument("--fixture", action="append", help="e.g. Vector3Tests, repeatable")
    parser.add_argument("--invariant-names", action="store_true",
                        help="allow named cultures with invariant data in both hosts")
    parser.add_argument("--batch", type=int, default=128, help="maximum number of rows per test process")
    args = parser.parse_args()
    modes = resolve_runners(parser, args)
    if args.batch < 1:
        parser.error("--batch must be positive")
    args.assembly = args.assembly.resolve()
    if args.assembly.suffix.lower() != ".dll" or not args.assembly.is_file():
        parser.error("--assembly should point to a built xUnit test DLL")
    config = args.assembly.with_suffix(".runtimeconfig.json")
    if not config.is_file() or not (args.assembly.parent / "xunit.core.dll").is_file():
        parser.error("use the test build output directory with its runtimeconfig.json and xUnit dependencies")
    args.tfm = json.loads(config.read_text(encoding="utf-8-sig"))["runtimeOptions"]["tfm"]
    work = work_directory(args, "numerics-")
    print(f"{args.assembly.name} test work in {work}", flush=True)
    rows, dll = discover(args, work)
    missing = set(args.fixture or []) - {row[0].split(".")[-1] for row in rows}
    if missing:
        parser.error(f"unknown fixture(s): {', '.join(sorted(missing))}")
    batches = list(chunks(rows, args.fixture, args.batch))
    total = sum(end - start for start, end in batches)
    print(f"Testing {total} of {len(rows)} xUnit rows", flush=True)

    def test(batch):
        start, end = batch
        summaries = []
        results = []
        for mode in ["coreclr", *modes]:
            results.extend(run_range(args, dll, start, end, mode, rows, summaries))
        return results, summaries

    reference = set()
    passed = Counter()
    native_entries = set()
    observed_entries = set()
    tested = set()
    stats_file = args.out.with_suffix(".llvm.csv")
    intervals = stats_file.open("w", newline="", encoding="utf-8") if "llvm" in modes else nullcontext()
    with intervals as metrics, args.out.open("w", newline="", encoding="utf-8") as f, ThreadPoolExecutor(args.jobs) as pool:
        if metrics:
            batch_csv = csv.writer(metrics)
            batch_csv.writerow(["first", "end_exclusive", "exit", "installed", *LLVM_METRICS])
        out = csv.writer(f)
        out.writerow(["id", "fixture", "method", "row", "mode", "result", "failure", "llvm_entry_installed",
                      "llvm_entry_observed", "llvm_batch_vm_entries"])
        for results, summaries in pool.map(test, batches):
            if metrics:
                batch_csv.writerows(summaries)
                metrics.flush()
            for i, mode, status, diag, native, observed, transfers in results:
                out.writerow([i, *rows[i][:3], mode, status, diag, native, observed,
                              transfers if mode == "llvm" else ""])
                if mode == "llvm":
                    tested.add(tuple(rows[i][:2]))
                    if native:
                        native_entries.add(tuple(rows[i][:2]))
                    if observed:
                        observed_entries.add(tuple(rows[i][:2]))
                if status == "PASS":
                    if mode == "coreclr":
                        reference.add(i)
                    elif i in reference and (mode != "llvm" or (native and observed and transfers > 0)):
                        passed[mode] += 1
            f.flush()
    print(f"CoreCLR {len(reference)}/{total} passed")
    for mode in modes:
        print(f"{mode} {passed[mode]}/{len(reference)} passed among CoreCLR passes")
    if "llvm" in modes:
        print(f"LLVM installed {len(native_entries)}/{len(tested)} distinct test entry methods")
        print(f"Observed LLVM execution in {len(observed_entries)}/{len(tested)} distinct test entry methods")
        print(f"LLVM process counters in {stats_file}")
    return int(len(reference) != total or any(passed[m] != total for m in modes))


if __name__ == "__main__":
    raise SystemExit(main())
