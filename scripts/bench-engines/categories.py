#!/usr/bin/env python3
"""Compare the JIT and the ahead-of-time compiler with Node on one small program per category of work.

With --limits the ratios to Node must not be more than --slack above those in the file, so that a change that
makes a category slower is noticed; --save writes the file."""
import argparse
import json
import math
import os
import shutil
import sys

from compare import HERE, run

SCRIPT = os.path.join(HERE, "categories.js")


def read(output):
    rows = (line.split("\t") for line in output.splitlines() if line.startswith("C\t"))
    return {name: (float(first), float(warm), value) for _, name, first, warm, value in rows}


def best(command, rounds):
    """Per category the least time of the first run and of a warm one."""
    out = {}
    for _ in range(rounds):
        for name, (first, warm, value) in read(run(command).stdout).items():
            old = out.get(name, (math.inf, math.inf, value))
            out[name] = (min(old[0], first), min(old[1], warm), value)
    return out


def slower(ratios, limits, slack):
    """The categories whose ratio is above its limit, with both."""
    return [(engine, name, ratio, limits[engine][name]) for engine, all_ in ratios.items() for name, ratio in all_.items()
            if ratio > limits.get(engine, {}).get(name, math.inf) * slack]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jit", type=os.path.abspath, help="the lumen executable")
    parser.add_argument("--aot", type=os.path.abspath, help="categories.js compiled ahead of time")
    parser.add_argument("--node", default=shutil.which("node"))
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--limits", help="a file of ratios that --save wrote")
    parser.add_argument("--save", help="write the ratios to this file")
    parser.add_argument("--slack", type=float, default=1.3, help="how many times its limit a ratio may be")
    args = parser.parse_args()
    node = best([args.node, SCRIPT], args.rounds)
    found = {name: best(command, args.rounds) for name, command in
             (("jit", args.jit and [args.jit, SCRIPT]), ("aot", args.aot and [args.aot])) if command}
    print(f"{'warm, times Node':24} {'node us':>9} " + " ".join(f"{e:>7}" for e in found) + f"   {'first run':>9} " + " ".join(f"{e:>7}" for e in found))
    ratios = {engine: {} for engine in found}
    wrong = []
    for name, (first, warm, value) in node.items():
        cells = [[], []]
        for engine, rows in found.items():
            if name not in rows or rows[name][2] != value:
                wrong.append(f"{engine}: {name} gives {rows.get(name, ('', '', 'nothing'))[2]} and not {value}")
                continue
            ratios[engine][name] = rows[name][1] / max(warm, 1e-5)
            cells[0].append(f"{ratios[engine][name]:7.2f}")
            cells[1].append(f"{rows[name][0] / max(first, 1e-4):7.1f}")
        print(f"{name:24} {warm * 1000:9.2f} {' '.join(cells[0])}   {first * 1000:9.0f} {' '.join(cells[1])}")
    for engine, all_ in ratios.items():
        logs = [math.log(max(r, 1e-3)) for r in all_.values()]
        print(f"{engine}: {math.exp(sum(logs) / max(len(logs), 1)):.2f} times Node (geometric mean), "
              f"{sum(r > 1.05 for r in all_.values())} of {len(all_)} slower than Node")
    if args.save:
        with open(args.save, "w", encoding="utf-8", newline="\n") as f:
            json.dump(ratios, f, indent=1, sort_keys=True)
    if args.limits:
        with open(args.limits, encoding="utf-8") as f:
            for engine, name, ratio, limit in slower(ratios, json.load(f), args.slack):
                wrong.append(f"{engine}: {name} takes {ratio:.2f} times Node, was {limit:.2f}")
    print("\n".join(wrong))
    return bool(wrong)


if __name__ == "__main__":
    sys.exit(main())
