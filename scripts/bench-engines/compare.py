#!/usr/bin/env python3
"""Run bench.js on several JavaScript engines and print the best time of each test."""
import argparse
import math
import os
import shutil
import subprocess
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))


def run(command, **settings):
    """Run a program without the LUMEN_* variables of the caller. It has to succeed."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("LUMEN_")}
    p = subprocess.run(command, env={**env, **settings}, timeout=600,
                       capture_output=True, encoding="utf-8", errors="replace")
    if p.returncode:
        raise RuntimeError(f"{command[0]} exited with {p.returncode}\n{p.stderr[-3000:]}")
    return p


def results_of(output):
    """The name, milliseconds and value of each test in what bench.js prints."""
    for line in output.splitlines():
        if line.startswith("R "):
            _, name, elapsed, result = line.split(maxsplit=3)
            yield name, float(elapsed), result


def only(source, test):
    """The bytes of bench.js, for one test or (without `test`) for all of them."""
    return f'var ONLY = "{test}";\n'.encode() + source if test else source


def engines(args):
    found = {}
    if args.qjs:
        found["qjs"] = ([args.qjs], {})
    if args.old:
        found["old-nojit"] = ([args.old], {"LUMEN_NO_JIT": "1"})
    found["new-nojit"] = ([args.lumen], {"LUMEN_NO_JIT": "1"})
    if args.old:
        found["old-jit"] = ([args.old], {})
    found["new-jit"] = ([args.lumen], {})
    node = args.node or shutil.which("node")
    if node:
        found["node"] = ([node], {})
    return found


def measure(found, script, rounds):
    times = {name: {} for name in found}
    results = {}
    for _ in range(rounds):
        for name, (command, extra) in found.items():
            for test, ms, result in results_of(run(command + [script], **extra).stdout):
                times[name][test] = min(ms, times[name].get(test, ms))
                results.setdefault(test, set()).add(result)
    return times, results


def geomean(times, base, other):
    shared = [t for t in times[base] if t in times[other]]
    return math.exp(sum(math.log(times[base][t] / times[other][t]) for t in shared) / len(shared))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lumen", type=os.path.abspath, help="the lumen executable to measure")
    parser.add_argument("--old", type=os.path.abspath, help="an earlier lumen executable to compare with")
    parser.add_argument("--qjs", type=os.path.abspath, help="the QuickJS executable")
    parser.add_argument("--node", help="the Node executable (default: the one on PATH)")
    parser.add_argument("--rounds", type=int, default=2)
    parser.add_argument("--only", help="run one test of bench.js")
    args = parser.parse_args()

    found = engines(args)
    with open(os.path.join(HERE, "bench.js"), "rb") as src:
        body = only(src.read(), args.only)
    with tempfile.TemporaryDirectory() as tmp:
        script = os.path.join(tmp, "bench.js")
        with open(script, "wb") as out:
            out.write(body)
        times, results = measure(found, script, args.rounds)

    print(f"{'test':11}" + "".join(f"{name:>11}" for name in found))
    for test in sorted(results, key=list(results).index):
        row = "".join(f"{times[name].get(test, float('nan')):11.2f}" for name in found)
        differs = "" if len(results[test]) == 1 else f"   RESULT DIFFERS {results[test]}"
        print(f"{test:11}{row}{differs}")
    print("\ngeomean speed of the new build (above 1 means it is faster than the other):")
    for new in ("new-nojit", "new-jit"):
        for name in found:
            if name != new and not name.startswith("new-") and times[name] and times[new]:
                print(f"  {new} vs {name}: {geomean(times, name, new):.2f}x")


if __name__ == "__main__":
    main()
