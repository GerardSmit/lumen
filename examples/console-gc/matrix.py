"""Render the guest results of the console workflow as a GitHub job summary.

Reads the emulator-PLATFORM artifacts of one workflow run. The exit status is 1 when a stage did not
succeed or a guest case failed.
"""
import argparse
from collections import defaultdict
from html import escape
import json
from pathlib import Path
import sys

import baseline
from run_tests import DEFAULTS

# Workflow step to row label. The steps of baseline.WHOLE_PROGRAMS run on the consoles listed there.
STAGES = {
    "sdk": "SDK", "archives": "Archives and GC workloads", "negative": "Injected failure",
    "contract": "C ABI, math and traps", "source": "Trap source line", "interop": "SDK boundary",
    "services": "Managed runtime services", "packet": "Native, bytecode and reload",
    "programs": "Whole programs", "game": "Game scripts", "baseline": "Image sizes",
}
GROUPS = {
    "gc": "GC workloads", "abi": "C ABI", "math": "Math", "trap": "Trap source line",
    "init": "Initialization guards", "native": "Calls to C", "sdk": "Calls to the SDK",
    "services": "Managed services", "javascript": "JavaScript", "typescript": "TypeScript",
    "lua": "Lua", "luau": "Luau", "python": "Python", "gdscript": "GDScript", "pascal": "Pascal",
    "test262": "Test262",
}


def read(path, fallback):
    return json.loads(path.read_text(encoding="utf-8")) if path.exists() else fallback


def group(name):
    """The row of a case. Programs, probes and game scripts count for their language."""
    first, _, rest = name.partition("/")
    return rest.partition("/")[0] if first in ("programs", "probes", "game", "corpus") else first


def packet_results(root):
    rows = []
    for p in DEFAULTS:
        report = read(root / f"emulator-{p}/packet/measurement.json", None)
        if not report:
            continue
        for label, prefix, metric, size in (("Packed vs direct", "packet/", "delta", "package"),
                                            ("Reload vs packed", "reload/", "reload_delta", "versions")):
            if metric not in report:
                continue
            data = report[metric]
            records = [v for im in report["images"].values() for n, v in im["cases"].items()
                       if n.startswith(prefix)]
            rows.append(f"| {p.upper()} | {label} | {sum(records)}/{len(records)} | {report[size]} | "
                        f"{data['text']:+,} | {data['data']:+,} | {data['bss']:+,} |")
    if not rows:
        return ""
    return "\n".join(["## Native and packed bytecode", "",
                      "All images use the same SDK shell and AOT caller. Deltas include embedded packages and test code.", "",
                      "| Target | Comparison | Checks | Packages (B) | Δ text (B) | Δ data (B) | Δ BSS (B) |",
                      "|---|---|---:|---:|---:|---:|---:|", *rows, "", ""])


def measurements(root):
    rows = []
    for platform in DEFAULTS:
        report = read(root / f"emulator-{platform}/baseline/{platform}.json", None)
        if not report:
            continue
        probes = report["cpu_model"]["probes"].values()
        peak = max(p.get("peak_requested", 0) for p in probes)
        stack = max(p["stack_touched"] for p in probes)
        for suite, images in report["images"].items():
            for key, image in images.items():
                sizes = image["sizes"]
                rows.append(f"| {key} | {suite} | {sizes['text']:,} | {sizes['data']:,} | {sizes['bss']:,} | "
                            f"{image['image_bytes']:,} | {peak:,} | {stack:,} |")
    if not rows:
        return ""
    return "\n".join(["## Image sizes and CPU probes (bytes)", "",
                      "Text includes read-only data. Peak requests and touched stack come from the separate "
                      "CPU workloads. These columns overlap and should not be added.", "",
                      "| Image | Suite | Text | Data | BSS | Packaged | Peak requested | Stack touched |",
                      "|---|---|---:|---:|---:|---:|---:|---:|", *rows, "", ""])


def stage_rows(root):
    """The rows, and one line for every stage that had to succeed and did not."""
    outcomes = {"success": "OK", "failure": "**FAIL**", "skipped": "skip", "cancelled": "cancel"}
    rows, problems = [], []
    steps = {p: read(root / f"emulator-{p}/stages.json", {}) for p in DEFAULTS}
    for stage, label in STAGES.items():
        row = []
        for platform in DEFAULTS:
            outcome = steps[platform].get(stage, {}).get("outcome")
            row.append(outcomes.get(outcome, "—"))
            assigned = stage not in baseline.WHOLE_PROGRAMS or platform in baseline.WHOLE_PROGRAM_CONSOLES
            if assigned and outcome != "success":
                problems.append(f"{platform}: {label}: {outcome or 'no result'}")
        rows.append(f"| {label} | " + " | ".join(row) + " |")
    return rows, problems


def summarize(folders, stages=()):
    """The table of all guest cases in these result folders, and the failures."""
    cells = defaultdict(list)
    incomplete = set()
    details = []
    for folder in folders:
        label = f"{folder.parent.name}/{folder.name}"
        runs = read(folder / "reports/summary.json", {}).get("runs", {})
        plan = read(folder / "tests/index.json", [])
        for key, run in runs.items():
            platform = key.split("/")[-1]
            if "error" in run:
                details.append(f"{label}/{key}: {run['error']}")
                if not plan and platform in DEFAULTS:
                    incomplete.add(("gc", platform))
                continue
            for name, passed in run["cases"].items():
                cells[group(name), platform].append(passed)
                if not passed:
                    details.append(f"{label}/{key}: {name} (guest first error {run['first_error']})")

        # A later image may time out after earlier cases in the same row passed.
        for i, (_, names) in enumerate(plan, 1):
            for platform in DEFAULTS:
                if not any(k.endswith("/" + platform) for k in runs):
                    continue
                if "cases" not in runs.get(f"batch-{i}/{platform}", {}):
                    incomplete.add(("gc", platform))
                    incomplete.update((group(name), platform) for name in names)

    def cell(row, platform):
        values = cells[row, platform]
        if not values:
            return "ERR" if (row, platform) in incomplete else "—"
        count = f"{sum(values)}/{len(values)}"
        if not all(values):
            count = f"**FAIL {count}**"
        return count + (" partial" if (row, platform) in incomplete else "")

    lines = ["## Console emulator results", "",
             "Passed / reported cases. — = no result. ERR = missing or failed boot.",
             "CPU-only checks are excluded.", "",
             "| Suite | " + " | ".join(p.upper() for p in DEFAULTS) + " |",
             "|---|" + "---:|" * len(DEFAULTS), *stages]
    for row, label in GROUPS.items():
        lines.append(f"| {label} | " + " | ".join(cell(row, p) for p in DEFAULTS) + " |")
    if details:
        lines += ["", "### Failed cases and runner errors", "", "<pre>"]
        lines.extend(escape(item[:500]) for item in details[:100])
        lines.append("</pre>")
        if len(details) > 100:
            lines.append("Showing the first 100 failures. See summary.json for all results.")
    return "\n".join(lines) + "\n", details


def artifacts(root):
    rows, problems = stage_rows(root)
    folders = [root / f"emulator-{p}" / suite for p in DEFAULTS for suite in baseline.suites(p)]
    table, details = summarize(folders, rows)
    return table + "\n" + measurements(root) + packet_results(root), problems + details


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--artifacts", type=Path, help="folder with the emulator-PLATFORM artifacts of a run")
    group.add_argument("--folders", type=Path, nargs="+", help="show the results of these --target-dir folders only")
    args = parser.parse_args()
    if args.artifacts:
        text, problems = artifacts(args.artifacts)
    else:
        text, problems = summarize(args.folders)
    print(text)
    if problems:
        print(*problems, sep="\n", file=sys.stderr)
    return int(bool(problems))


if __name__ == "__main__":
    sys.exit(main())
