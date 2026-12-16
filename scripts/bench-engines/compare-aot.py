#!/usr/bin/env python3
"""Compare the shared bytecode interpreter and native images with QuickJS-ng.

Pass the bench.js used by Ember's docs/benchmarking.md unchanged. The script
provides the timing loop. Only the R lines are measured, never compilation.
"""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time

CASES = ("loop", "calls", "nbody", "matrix", "typedArray", "entities", "alloc",
         "vectors", "closures", "sort", "strings", "map", "json", "regexp")


def run(command, **settings):
    env = {k: v for k, v in os.environ.items() if not k.startswith("LUMEN_")}
    p = subprocess.run(command, env={**env, **settings}, timeout=600,
                       capture_output=True, encoding="utf-8", errors="replace")
    if p.returncode:
        raise RuntimeError(f"{command[0]} exited with {p.returncode}\n{p.stderr[-3000:]}")
    return p


def measure(command, env, tests, expected, installations):
    # No optimizer should run in either timed Lumen process. A mode
    # regression must fail the comparison even if the script's answers match.
    if env.get("LUMEN_VM_JIT") in ("off", "aot-only"):
        env = dict(env, LUMEN_OPT_STATS="1")
    p = run(command, **env)
    if "lumen-opt id=" in p.stderr:
        raise RuntimeError(f"unexpected runtime compilation in {command[0]}")
    if env.get("LUMEN_VM_JIT") == "aot-only":
        match = re.search(r"installed native image for ([1-9]\d*) of (\d+) prototypes", p.stderr)
        if not match or "native image not loaded" in p.stderr:
            raise RuntimeError(f"no active native image\n{p.stderr[-3000:]}")
        entries = p.stderr.count("entering native image for ")
        installed, prototypes = int(match[1]), int(match[2])
        if entries == 0:
            raise RuntimeError(f"installed native code was never entered\n{p.stderr[-3000:]}")
        if "[vm-jit] retire " in p.stderr:
            raise RuntimeError(f"native code retired during execution\n{p.stderr[-3000:]}")
        if not entries <= installed <= prototypes:
            raise RuntimeError(f"inconsistent native entry counts\n{p.stderr[-3000:]}")
        installations.append({"installed": installed, "prototypes": prototypes,
                              "entered_from_vm": entries, "retired": 0})
        print(f"Installed {match[1]}/{match[2]} prototypes, entered {entries} from the VM", flush=True)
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


def selected(source, name):
    return f'var ONLY = "{name}";\n'.encode() + source


def verify_cases(directory, native, level, source, expected):
    """Repeat each case alone after timing. An entry elsewhere cannot hide a fallback."""
    coverage = {}
    for name in expected:
        script = directory / f"{name}.js"
        image = directory / f"{name}.lmc"
        script.write_bytes(selected(source, name))
        entries = []
        print(f"Checking {name} in isolation", flush=True)
        run([native, "compile", script, image], LUMEN_OPT_LEVEL=level)
        try:
            measure([native, "run", image], {"LUMEN_VM_JIT": "aot-only", "LUMEN_VM_JIT_LOG": "1"},
                    [name], expected, entries)
        except RuntimeError as err:
            raise RuntimeError(f"{name}: {err}") from err
        coverage[name] = entries[0]
    return coverage


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("script", type=Path)
    parser.add_argument("--qjs", required=True, type=Path)
    suffix = ".exe" if os.name == "nt" else ""
    parser.add_argument("--lumen", type=Path, default=Path(f"target/release/lumen{suffix}"))
    parser.add_argument("--native", type=Path, default=Path(f"target/release/examples/native_image{suffix}"))
    parser.add_argument("--rounds", default=2, type=int)
    parser.add_argument("--level", choices=("fast", "balanced", "speed", "size"), default="size")
    parser.add_argument("--only", choices=CASES)
    parser.add_argument("--output", type=Path, help="write all samples and checked results to JSON")
    parser.add_argument("--require-faster", action="store_true",
                        help="require a native entry per isolated case and both geometric mean speedups above 1")
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("--rounds must be positive")
    tests = [args.only] if args.only else CASES
    expected = {}
    installations = []
    source = args.script.read_bytes()
    digest = hashlib.sha256(source).hexdigest()
    with tempfile.TemporaryDirectory() as work:
        # A concurrent checkout update must not change the workload between
        # compiling the image and timing the engines in separate processes.
        script = Path(work) / "bench.js"
        if args.only:
            source = selected(source, args.only)
        script.write_bytes(source)
        image = Path(work) / "script.lmc"
        start = time.perf_counter()
        run([args.native, "compile", script, image], LUMEN_OPT_LEVEL=args.level)
        compile_ms = (time.perf_counter() - start) * 1000
        image_bytes = image.stat().st_size
        print(f"Native image {image_bytes} bytes, level {args.level}, "
              f"compile process {compile_ms:.1f} ms", flush=True)
        engines = {
            "qjs": ([args.qjs, script], {}),
            "interpreter": ([args.lumen, script], {"LUMEN_NO_JIT": "1", "LUMEN_VM_JIT": "off"}),
            "aot": ([args.native, "run", image], {"LUMEN_VM_JIT": "aot-only", "LUMEN_VM_JIT_LOG": "1"}),
        }
        samples = {name: [] for name in engines}
        order = list(engines)
        for i in range(args.rounds):
            for name in order:
                times = measure(*engines[name], tests, expected, installations)
                samples[name].append(times)
                print(f"Round {i + 1} {name} " + " ".join(f"{t}={ms:g}" for t, ms in times.items()), flush=True)
            order = order[1:] + order[:1]
        isolated = {}
        if args.only:
            isolated[args.only] = installations[0]
        elif args.require_faster:
            isolated = verify_cases(Path(work), args.native, args.level, source, expected)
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
                  "results": expected, "native_rounds": installations,
                  "isolated_native": isolated, "compile_process_ms": compile_ms,
                  "image_bytes": image_bytes, "samples_ms": samples, "best_ms": best,
                  "speedup_vs_qjs": scores}
        args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if args.require_faster and any(s["geomean"] <= 1 for s in scores.values()):
        raise SystemExit("At least one mode did not beat QuickJS-ng")


if __name__ == "__main__":
    main()
