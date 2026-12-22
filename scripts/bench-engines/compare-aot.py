#!/usr/bin/env python3
"""Compare the bytecode interpreter and ahead-of-time compiled code with QuickJS-ng.

Pass the bench.js used by Ember's docs/benchmarking.md unchanged. The script
provides the timing loop. Only the R lines are measured, never compilation.
"""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "examples/console-gc"))
import programs  # noqa: E402

CASES = ("loop", "calls", "nbody", "matrix", "typedArray", "entities", "alloc",
         "vectors", "closures", "sort", "strings", "map", "json", "regexp")
SUFFIX = ".exe" if os.name == "nt" else ""


def run(command, **settings):
    env = {k: v for k, v in os.environ.items() if not k.startswith("LUMEN_")}
    p = subprocess.run(command, env={**env, **settings}, timeout=600,
                       capture_output=True, encoding="utf-8", errors="replace")
    if p.returncode:
        raise RuntimeError(f"{command[0]} exited with {p.returncode}\n{p.stderr[-3000:]}")
    return p


def measure(command, env, tests, expected):
    p = run(command, **env)
    # The interpreter must stay one. A mode regression must fail the
    # comparison even if the script's answers match.
    if "lumen-opt id=" in p.stderr:
        raise RuntimeError(f"unexpected runtime compilation in {command[0]}")
    times = {}
    for line in p.stdout.splitlines():
        if not line.startswith("R "):
            continue
        _, name, elapsed, result = line.split(maxsplit=3)
        if name in times or name not in tests:
            raise ValueError(f"duplicate or unexpected result for {name}")
        # The suite joins differing results from its inner rounds with '/'.
        # All 14 current results are scalar numbers, including fixed decimals.
        if "/" in result or not math.isfinite(float(result)):
            raise ValueError(f"{name} returned inconsistent or non-finite results: {result}")
        if result != expected.setdefault(name, result):
            raise ValueError(f"{name} returned {result}, expected {expected[name]}")
        ms = float(elapsed)
        if not math.isfinite(ms) or ms <= 0:
            raise ValueError(f"invalid timing for {name}: {ms}")
        times[name] = ms
    if missing := set(tests) - times.keys():
        raise ValueError(f"missing results for {sorted(missing)}")
    return times


def build(tools, script, folder, level):
    """Compile and link the script. Returns the executable and what it cost."""
    obj, exe = folder / "bench.o", folder / ("bench" + SUFFIX)
    start = time.perf_counter()
    built = programs.run_process([*programs.compile_command(tools.lumen, script, obj, "obj"), "--llvm-opt", level],
                                 tools.timeouts["compile"])
    compile_ms = (time.perf_counter() - start) * 1000
    if built.status != 0 or not obj.is_file():
        raise RuntimeError(f"cannot compile the script\n{built.stderr[-3000:]}")
    archive = tools.archive_for(programs.runtime_services(built.stderr))
    linked = programs.run_process(tools.link_command(obj, exe, archive), tools.timeouts["link"])
    if linked.status != 0 or not exe.is_file():
        raise RuntimeError(f"cannot link the program\n{linked.stderr[-3000:]}")
    return exe, {"compile_process_ms": compile_ms, "object_bytes": obj.stat().st_size,
                 "executable_bytes": exe.stat().st_size}


def toolchain(lumen, target_dir):
    return programs.build_tools(SimpleNamespace(
        lumen=lumen, target_dir=target_dir, wasm=False, only=[], rebuild=False, timeout=600,
        compile_timeout=600, services=[]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("script", type=Path)
    parser.add_argument("--qjs", required=True, type=Path)
    parser.add_argument("--lumen", type=Path, default=ROOT / f"target/release/lumen-cli{SUFFIX}",
                        help="lumen-cli with the js and llvm features")
    parser.add_argument("--target-dir", type=Path, default=programs.HERE / "target/programs",
                        help="where the runtime library is built")
    parser.add_argument("--rounds", default=2, type=int)
    parser.add_argument("--level", choices=("none", "speed", "size"), default="speed")
    parser.add_argument("--only", choices=CASES)
    parser.add_argument("--output", type=Path, help="write all samples and checked results to JSON")
    parser.add_argument("--require-faster", action="store_true",
                        help="require both geometric mean speedups above 1")
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("--rounds must be positive")
    tests = [args.only] if args.only else CASES
    expected = {}
    source = args.script.read_bytes()
    digest = hashlib.sha256(source).hexdigest()
    tools = toolchain(args.lumen, args.target_dir)
    with tempfile.TemporaryDirectory() as work:
        # A concurrent checkout update must not change the workload between
        # compiling the program and timing the engines in separate processes.
        script = Path(work) / "bench.js"
        if args.only:
            source = f'var ONLY = "{args.only}";\n'.encode() + source
        script.write_bytes(source)
        exe, cost = build(tools, script, Path(work), args.level)
        print(f"Executable {cost['executable_bytes']} bytes, level {args.level}, "
              f"compile process {cost['compile_process_ms']:.1f} ms", flush=True)
        engines = {
            "qjs": ([args.qjs, script], {}),
            "interpreter": ([args.lumen, script], {"LUMEN_NO_JIT": "1", "LUMEN_VM_JIT": "off", "LUMEN_OPT_STATS": "1"}),
            "aot": ([exe], {}),
        }
        samples = {name: [] for name in engines}
        order = list(engines)
        for i in range(args.rounds):
            for name in order:
                times = measure(*engines[name], tests, expected)
                samples[name].append(times)
                print(f"Round {i + 1} {name} " + " ".join(f"{t}={ms:g}" for t, ms in times.items()), flush=True)
            order = order[1:] + order[:1]
    best = {k: {t: min(r[t] for r in runs) for t in tests} for k, runs in samples.items()}
    print(f"{'case':<12}{'QuickJS':>12}{'interpreter':>14}{'AOT':>12}{'QJS / interp':>14}{'QJS / AOT':>12}")
    for t in tests:
        q, i, a = (best[k][t] for k in ("qjs", "interpreter", "aot"))
        print(f"{t:<12}{q:12.3f}{i:14.3f}{a:12.3f}{q/i:13.3f}x{q/a:11.3f}x")
    scores = {}
    for engine in ("interpreter", "aot"):
        ratios = [best["qjs"][t] / best[engine][t] for t in tests]
        wins = sum(r > 1 for r in ratios)
        scores[engine] = {"geomean": math.prod(ratios) ** (1 / len(tests)), "wins": wins}
        print(f"{engine} vs QuickJS-ng {scores[engine]['geomean']:.3f}x geomean, "
              f"{wins}/{len(tests)} wins")
    if args.output:
        report = {"script_sha256": digest, "level": args.level, "only": args.only,
                  "results": expected, **cost, "samples_ms": samples, "best_ms": best,
                  "speedup_vs_qjs": scores}
        args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if args.require_faster and any(s["geomean"] <= 1 for s in scores.values()):
        raise SystemExit("At least one mode did not beat QuickJS-ng")


if __name__ == "__main__":
    main()
