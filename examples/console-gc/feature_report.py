"""Join standalone compiler outcomes with the guest's per-case verdicts."""
from collections import defaultdict
from html import escape
import re

import suite_inventory

from feature_sources import LANGUAGES, PLANS

GROUPS = {
    "Native compilation": ("multiply_add", "divide", "loop", "helper", "recursion", "struct_copy", "vector"),
    "Numeric built-ins": ("heading", "round_and_root", "rounding", "extrema", "word_math", "elementary"),
    "Integer semantics": ("logical_shift", "word_wrap", "integer_divide", "minimum_quotient"),
    "Language semantics": ("logical_and", "signed_shift", "absolute", "strings", "unicode", "arrays", "generic", "generic_type"),
    "Numeric collections": ("number_map", "number_set", "number_has", "list_window", "list_sum", "list_order"),
    "Runtime integration": ("record-fields", "managed-scene", "allocation", "closure", "exceptions", "dispatch", "dispatch_difference"),
}


def read(path):
    return suite_inventory.read(path) if path.is_file() else {}


def runs(folder, platform):
    """Only take distinct boolean verdicts from the requested platform."""
    observed = set()
    for key, run in read(folder / "reports/summary.json").get("runs", {}).items():
        if key == "config" and "error" in run and "cases" not in run:
            yield key, run
            continue
        if not re.fullmatch(r"(?:batch-[1-9][0-9]*/)?" + re.escape(platform), key):
            raise ValueError(f"{platform}: unexpected guest run {key!r}")
        for test, passed in run.get("cases", {}).items():
            if type(passed) is not bool:
                raise ValueError(f"{key}: malformed verdict for {test}")
            if test.startswith("gc/"):
                continue
            if test in observed:
                raise ValueError(f"{platform}: duplicate verdict for {test}")
            observed.add(test)
        yield key, run


def collect(jobs):
    """jobs maps platform to (main suite directory, feature suite directory)."""
    from suspension import PROBES
    suspension = {f"{lang}/{name}" for lang, probes in PROBES.items() for name in probes}
    cells = {}
    diagnostics = defaultdict(list)
    for platform, (base, folder) in jobs.items():
        exports = read(folder / "features.json")
        # A scalar refusal can have a proven managed implementation. Keep
        # compiler errors visible and require the matching guest verdict.
        managed = {}
        evidence = []
        for phase in ("storage", "calls", "suspension"):
            suite = folder.parent / phase
            accepted = read(suite / "exports/features.json")
            if managed.keys() & accepted.keys():
                raise ValueError(f"duplicate managed evidence for {platform}")
            assigned = {f"{lang}/{case}" for lang, plan in PLANS.items() for case in plan["profiles"][phase]}
            managed.update(accepted)
            evidence.append((suite, accepted, assigned))
        for name, result in exports.items():
            if name in managed and result["status"] == "unsupported":
                continue
            status = result["status"]
            cells[name, platform] = {"unsupported": "U", "error": "**ERR**", "exported": "—"}[status]
            if status != "exported":
                reason = result["reason"].split(": cannot export ")[-1]
                diagnostics[name, reason].append(platform)
        for key, run in runs(folder, platform):
            if "error" in run:
                diagnostics[key, run["error"]].append(platform)
                continue
            for name, passed in run["cases"].items():
                if exports.get(name, {}).get("status") == "exported":
                    cells[name, platform] = "OK" if passed else "**FAIL**"
        # A suspension probe has its own inventory, separate from the
        # scalar candidates. Only its corresponding boot can supply M.
        def needs_managed(name):
            return name in suspension or exports.get(name, {}).get("status") == "unsupported"

        for name, result in managed.items():
            if not needs_managed(name):
                continue
            if result["status"] == "exported":
                cells[name, platform] = "—"
            else:
                cells[name, platform] = "**ERR**"
                diagnostics[name, result["reason"]].append(platform)
        for suite, accepted, assigned in evidence:
            if accepted.keys() - assigned:
                raise ValueError(f"{platform}: probe in wrong service group {suite.name}")
            for key, run in runs(suite, platform):
                if "error" in run:
                    diagnostics[key, run["error"]].append(platform)
                    continue
                for name, passed in run.get("cases", {}).items():
                    if needs_managed(name) and accepted.get(name, {}).get("status") == "exported":
                        cells[name, platform] = "M" if passed else "**FAIL**"
        for _, run in runs(base, platform):
            if "error" in run:
                continue
            for name, passed in run.get("cases", {}).items():
                if name.endswith(("/record-fields", "/managed-scene")):
                    cells[name, platform] = "OK" if passed else "**FAIL**"

    return cells, diagnostics


def render(jobs, labels, evidence=None):
    from suspension import PROBES
    cells, diagnostics = evidence if evidence is not None else collect(jobs)
    lines = ["## Standalone AOT feature probes", "",
             "OK = passed on the guest · M = passed with managed services · FAIL = wrong guest result · U = compiler rejected this probe · "
             "ERR = unexpected compilation error · — = not tested or no guest result.", "",
             "Each probe covers one example. Record and scene tests use host-managed objects.", ""]
    groups = {k: [(lang, key) for key in keys for lang in LANGUAGES] for k, keys in GROUPS.items()}
    groups["Suspension and host checkpoints"] = [(lang, key) for lang, tests in PROBES.items() for key in tests]
    for group, probes in groups.items():
        lines += [f"### {group}", "", "| Language / probe | " + " | ".join(p.upper() for p in jobs) + " |",
                  "|---|" + "---:|" * len(jobs)]
        for language, feature in probes:
            name = f"{language}/{feature}"
            row = [cells.get((name, p), "—") for p in jobs]
            title = feature.replace("_", " ").replace("-", " ")
            lines.append(f"| {labels[language]} / {title} | " + " | ".join(row) + " |")
        lines.append("")
    if diagnostics:
        lines += ["<details><summary>Compiler and runner diagnostics</summary>", "", "<pre>"]
        for (name, reason), platforms in sorted(diagnostics.items()):
            prefix = "all" if len(platforms) == len(jobs) else ", ".join(platforms)
            lines.append(escape(f"{name} ({prefix})  {reason[:420]}"))
        lines += ["</pre>", "", "</details>", ""]
    return "\n".join(lines)
