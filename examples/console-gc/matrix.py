"""Render the console workflow's guest results as a GitHub job summary."""
from collections import defaultdict
from html import escape
import json
from pathlib import Path
import sys

import feature_report
import hardware
from run_tests import DEFAULTS


LANGUAGES = {
    "javascript": "JavaScript", "typescript": "TypeScript", "lua": "Lua",
    "luau": "Luau", "python": "Python", "gdscript": "GDScript",
    "pascal": "Pascal", "cil": "C# (CIL)", "test262-numeric": "Test262 (numeric)",
    "gc": "GC probes", "game": "Mixed game",
}


def read(path, fallback):
    return json.loads(path.read_text(encoding="utf-8")) if path.exists() else fallback


def artifacts(root, evidence=None, hardware_report=None):
    folders = []
    stages = {}
    jobs = {}
    for platform in DEFAULTS:
        path = root / f"emulator-{platform}"
        folders.extend([(path / "consoles", False), (path / "game", True)])
        jobs[platform] = (path / "consoles", path / "features")
        status = path / "stages.txt"
        if status.exists():
            stages[platform] = status.read_text(encoding="utf-8").split()
    device = "" if hardware_report is None else hardware.render(hardware_report)
    return (summarize(folders, stages) + "\n" + device + "\n" + measurements(root)
            + packet_results(root) + managed_results(root) + feature_report.render(jobs, LANGUAGES, evidence))


def packet_results(root):
    rows = []
    for p in ("ds", "gc"):
        report = read(root / f"emulator-{p}/packet/measurement.json", None)
        if not report:
            continue
        for label, group, metric, size in (("Packed vs direct", "packet/", "delta", "package"),
                                           ("Reload vs packed", "reload/", "reload_delta", "versions")):
            if metric not in report:
                continue
            data = report[metric]
            records = [v for im in report["images"].values() for n, v in im["cases"].items()
                       if n.startswith(group)]
            rows.append(f"| {p.upper()} | {label} | {sum(records)}/{len(records)} | {report[size]} | "
                        f"{data['text']:+,} | {data['data']:+,} | {data['bss']:+,} |")
    if not rows:
        return ""
    return "\n".join(["## Native and packed bytecode", "",
                      "All images use the same SDK shell and AOT caller. Deltas include embedded packages and test code.", "",
                      "| Target | Comparison | Checks | Packages (B) | Δ text (B) | Δ data (B) | Δ BSS (B) |",
                      "|---|---|---:|---:|---:|---:|---:|", *rows, "", ""])


def managed_results(root):
    rows = []
    for platform in ("ds", "gc"):
        folder = root / f"emulator-{platform}" / "managed"
        runs = read(folder / "reports/summary.json", {}).get("runs", {})
        for mode in ("none", "size"):
            data = read(folder / "exports" / mode / platform / "measurement.json", None)
            if not data:
                continue
            result = data["managed"]
            values = [value for run in runs.values() for case, value in run.get("cases", {}).items()
                      if case.startswith(f"managed/{mode}/")]
            guest = f"{sum(values)}/{len(values)}" if values else "—"
            rows.append(f"| {platform.upper()} | {mode} | {guest} | {data['delta']['text']:+,} | "
                        f"{result['peak_requested']:,} | {result['stack_touched']:,} | "
                        f"{result['oom_sites_verified']} | {result['median_host_ns'] / 1e6:.3f} |")
    if not rows:
        return ""
    return "\n".join(["## Managed array experiment", "",
                      "Guest results come from SDK images. Size deltas, requested bytes, stack, refused "
                      "allocations and median host elapsed time come from separate CPU model runs.", "",
                      "| Target | LLVM | Guest | Text delta (B) | Peak (B) | Stack (B) | Refusals | Host ms |",
                      "|---|---|---:|---:|---:|---:|---:|---:|", *rows, "", ""])


def measurements(root):
    rows, functions = [], []
    for platform in DEFAULTS:
        report = read(root / f"emulator-{platform}/baseline/{platform}.json", None)
        if not report:
            continue
        probes = report["cpu_model"]["probes"].values()
        peak = max(p.get("peak_requested", 0) for p in probes)
        stack = max(p["stack_touched"] for p in probes)
        for suite in ("features", "storage", "calls", "suspension", "conformance"):
            for key, image in report["images"].get(suite, {}).items():
                for name, body in sorted(image.get("bodies", {}).items()):
                    if not name.startswith("lumen_v1_"):
                        functions.append(f"| {key} | {suite} | {name} | {body['bytes']:,} |")
        for key, image in report["images"]["features"].items():
            sizes = image["sizes"]
            rows.append(f"| {key} | {sizes['text']:,} | {sizes['data']:,} | {sizes['bss']:,} | "
                        f"{image['image_bytes']:,} | {peak:,} | {stack:,} |")
    if not rows:
        return ""
    costs = []
    if functions:
        costs = ["<details><summary>Linked entry sizes</summary>", "",
                 "Only the named machine-code body is counted. Shared code, callbacks and read-only "
                 "data are in the full image totals. Folded bodies may share an address.", "",
                 "| Image | Suite | Symbol | Bytes |", "|---|---|---|---:|", *functions, "", "</details>", ""]
    return "\n".join(["## Feature image sizes and CPU probes (bytes)", "",
                      "Text includes read-only data. Peak requests and touched stack come from the separate "
                      "CPU workloads. These columns overlap and should not be added.", "",
                      "| Image | Text | Data | BSS | Packaged | Peak requested | Stack touched |",
                      "|---|---:|---:|---:|---:|---:|---:|", *rows, "", *costs, ""])


def render(base, game):
    return summarize([(base, False), (game, True)])


def summarize(folders, stages=None):
    cells = defaultdict(list)
    incomplete = set()
    details = []
    skipped = 0
    hosted = None
    for folder, game in folders:
        hosted = read(folder / "reports/hosted/test262-report/summary.json", hosted)
        label = f"{folder.parent.name}/{folder.name}" if stages is not None else folder.name
        runs = read(folder / "reports/summary.json", {}).get("runs", {})
        plan = read(folder / "tests/index.json", [])
        for key, run in runs.items():
            platform = key.split("/")[-1]
            if "error" in run:
                details.append(f"{label}/{key}: {run['error']}")
                if not plan and platform in DEFAULTS:
                    incomplete.update((group, platform) for group in LANGUAGES
                                      if (group == "game") == game)
                continue
            for name, passed in run["cases"].items():
                group = name.partition("/")[0]
                cells[group, platform].append(passed)
                if not passed:
                    details.append(f"{label}/{key}: {name} (guest first error {run['first_error']})")
            if not game:
                skipped = max(skipped, sum(run.get("batch", {}).get("unsupported", {}).values()))

        # A later shard may time out after earlier cases in the same row passed.
        for i, (_, names) in enumerate(plan, 1):
            for platform in DEFAULTS:
                if not any(k.endswith("/" + platform) for k in runs):
                    continue
                key = f"batch-{i}/{platform}"
                if "cases" not in runs.get(key, {}):
                    incomplete.add(("gc", platform))
                    incomplete.update((name.partition("/")[0], platform) for name in names)

    def cell(group, platform):
        values = cells[group, platform]
        if not values:
            return "ERR" if (group, platform) in incomplete else "—"
        count = f"{sum(values)}/{len(values)}"
        if not all(values):
            count = f"**FAIL {count}**"
        return count + (" partial" if (group, platform) in incomplete else "")

    lines = ["## Console emulator results", "",
             "Passed / reported cases. — = no result. ERR = missing or failed boot.",
             "CPU-only checks are excluded.", "",
             "| Suite | " + " | ".join(p.upper() for p in DEFAULTS) + " |",
             "|---|" + "---:|" * len(DEFAULTS)]
    if stages is not None:
        for i, stage in enumerate(("SDK", "Language suite", "Game", "Negative control", "Feature probes", "Baseline", "Native ABI, math and traps",
                                   "Hosted numeric references", "Guest trap source line", "State and SDK failure control",
                                   "C# managed arrays and allocation failures", "Managed storage and language adapters",
                                   "Managed calls, captures and exceptions", "Suspension and host checkpoints",
                                   "Original reference scripts", "Native, bytecode and reload",
                                   "Dynamic-tier programs")):
            outcomes = {"success": "OK", "failure": "**FAIL**", "skipped": "skip", "cancelled": "cancel"}
            row = [outcomes.get(stages[p][i], "—") if i < len(stages.get(p, ())) else "—" for p in DEFAULTS]
            lines.append(f"| {stage} | " + " | ".join(row) + " |")
    for group, label in LANGUAGES.items():
        lines.append(f"| {label} | " + " | ".join(cell(group, p) for p in DEFAULTS) + " |")
    if skipped:
        lines += ["", f"Test262 adapter skipped {skipped:,} unsupported files (excluded from totals)."]
    if hosted:
        counts = hosted["total"]
        lines += ["", f"Full Test262 (host VM): {counts['pass']} passed, "
                  f"{counts['fail']} failed, {counts['skip']} skipped."]
    if details:
        lines += ["", "### Failed cases and runner errors", "", "<pre>"]
        lines.extend(escape(item[:500]) for item in details[:100])
        lines.append("</pre>")
        if len(details) > 100:
            lines.append("Showing the first 100 failures. See summary.json for all results.")
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    if sys.argv[1] == "--artifacts":
        print(artifacts(Path(sys.argv[2])))
    else:
        print(render(Path(sys.argv[1]), Path(sys.argv[2])))
        if len(sys.argv) == 4:
            print(feature_report.render({"gba": (Path(sys.argv[1]), Path(sys.argv[3]))}, LANGUAGES))
