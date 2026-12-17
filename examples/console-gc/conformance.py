"""Separate native feature evidence from the pinned language suite goals."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re

import cases
import feature_report
import features
import originals
import hardware
from feature_sources import LANGUAGES, PLANS, programs
from suite_inventory import DATA, digest, encode, load, read

# JS and TS share a suite. Lua and Luau currently share the upstream script
# inventory. Neither sharing arrangement transfers results across languages.
SUITES = {
    "javascript": {"test262"}, "typescript": {"test262", "typescript"},
    "lua": {"luau"}, "luau": {"luau"}, "python": {"python", "cpython"},
    "gdscript": {"gdscript"}, "pascal": {"pascal"},
    "cil": {"cil", "runtime-jit", "runtime-vectors"},
}
ACTIVE = ("scalar", "storage", "calls", "suspension")
TARGETS = frozenset(cases.TARGETS)


def profiles(language, plan, names, suspension):
    if (plan["language"] != language or set(plan["suites"]) != SUITES[language]
            or set(plan["targets"]) != TARGETS or len(plan["targets"]) != len(TARGETS)
            or set(plan["profiles"]) != set(ACTIVE) | {"not_yet"}):
        raise ValueError(f"{language}: unknown or missing profile or reference suite")
    rows = plan["profiles"]
    all_tests = [key for tests in rows.values() for key in tests]
    if (not all(isinstance(tests, list) for tests in rows.values())
            or len(all_tests) != len(set(all_tests))
            or set(all_tests) != names | suspension
            or set(rows["suspension"]) != suspension
            or not features.original(language) <= set(rows["scalar"])):
        raise ValueError(f"{language}: missing, duplicate or unclassified source probe")


def classify(name, names, policy):
    if set(policy) != {"required", "excluded", "not_yet"}:
        raise ValueError(f"{name}: unknown classification")
    required, excluded = policy["required"], policy["excluded"]
    if (not isinstance(required, dict) or not isinstance(excluded, dict)
            or set(required) & set(excluded) or (set(required) | set(excluded)) - names):
        raise ValueError(f"{name}: overlapping classifications or unknown test")
    pending = names - required.keys() - excluded.keys()
    if digest(encode(pending)) != policy["not_yet"]:
        raise ValueError(f"{name}: unclassified or removed tests, review the pending inventory")
    for test, targets in required.items():
        if (not isinstance(targets, list) or not {"ds", "gc"} <= set(targets) <= TARGETS
                or len(set(targets)) != len(targets)):
            raise ValueError(f"{name}/{test}: missing endian pair, duplicate or unknown target")
    for test, rule in excluded.items():
        if (not isinstance(rule, dict) or set(rule) != {"reason", "review", "diagnostic"}
                or not all(isinstance(v, str) and v.strip() for v in rule.values())
                or not re.fullmatch(r"https://\S+|[0-9a-f]{40}", rule["review"])):
            raise ValueError(f"{name}/{test}: exclusion needs a reason, review link or commit and diagnostic")
    return len(pending)


def check_plans():
    import suspension
    pins, inventories = load()
    programs_by_language = programs()
    pending = {}
    if set(SUITES) != set(LANGUAGES) or set().union(*SUITES.values()) != inventories.keys():
        raise ValueError("language suite inventory changed")
    for language, plan in PLANS.items():
        sources = features.cil_probes() if language == "cil" else programs_by_language[language]
        profiles(language, plan, set(sources), set(suspension.PROBES.get(language, {})))
        for suite, policy in plan["suites"].items():
            pending[language, suite] = classify(suite, inventories[suite], policy)
    scripts = originals.planned()
    if sorted({originals.language(spec) for spec in scripts.values()}) != originals.languages():
        raise ValueError("unhandled reference suite")
    for key, spec in scripts.items():
        # Check the per-language source oracle even in a plan-only job.
        list(originals.rows(key, spec))
    numeric = read(DATA / "test262-numeric.json")
    if not numeric or numeric.keys() - inventories["test262"] or any(type(n) is not int or n < 1 for n in numeric.values()):
        raise ValueError("invalid numeric Test262 projection")
    return pins, pending, numeric


def check_projection(exported):
    """The numeric adapter must account for *every* original file exactly once."""
    _, inventories = load()
    actual = {}
    seen = set()
    for group in ("cases", "skipped"):
        for row in exported[group]:
            prefix, _, name = row["name"].partition("/")
            if prefix != "test262-numeric" or name in seen:
                raise ValueError(f"duplicate or invalid projection {name}")
            seen.add(name)
            if group == "cases":
                actual[name] = len(row["checks"])
            elif not row.get("reason"):
                raise ValueError(f"missing numeric adapter refusal for {name}")
    if seen != inventories["test262"] or actual != read(DATA / "test262-numeric.json"):
        raise ValueError("Test262 projection changed, review file names and assertions before updating the pin")


def suite_results(policy, results, excluded):
    """Count assignments, not files. Unrun assignments always stay in the denominator."""
    counts = Counter(required=len(policy["required"]), exclusions=len(policy["excluded"]))
    for test, targets in policy["required"].items():
        for target in targets:
            counts["assignments"] += 1
            if results.get((test, target)) is True:
                counts["passed"] += 1
            else:
                counts["missing_or_failed"] += 1
    for test, rule in policy["excluded"].items():
        refusal = excluded.get(test, {})
        if refusal.get("status") != "unsupported" or refusal.get("diagnostic") != rule["diagnostic"]:
            counts["unverified_exclusions"] += 1
    return counts


def reference_results(root, build, pins):
    """Only original-script guest results with the matching build and suite pin qualify."""
    results = {}
    refusals = {}
    for platform in cases.TARGETS:
        folder = root / ("emulator-" + platform) / "conformance"
        for (lang, suite, test), verdict in originals.evidence(folder, platform, build).items():
            results.setdefault((lang, suite), {})[test, platform] = verdict["passed"]
        # A compiler refusal is a separate artifact. A claimed pass here
        # can never substitute for the linked executable and guest record.
        path = folder / "results.json"
        if not path.is_file():
            continue
        record = read(path)
        if not build or record["build"] != build or record["platform"] != platform:
            raise ValueError(f"stale or foreign reference report for {platform}")
        for row in record["tests"]:
            lang, suite, test = row["language"], row["suite"], row["test"]
            policy = PLANS[lang]["suites"][suite]
            if row["pin"] != pins[suite]["sha256"]:
                raise ValueError(f"stale test inventory for {lang}/{suite}")
            if test not in policy["excluded"]:
                raise ValueError(f"standalone status is not original guest evidence for {test}")
            previous = refusals.setdefault((lang, suite), {}).setdefault(test, row)
            if previous != row:
                raise ValueError(f"inconsistent refusal for {test}")
    return results, refusals


def projection_results(jobs, numeric):
    rows = {}
    for platform, (base, _) in jobs.items():
        observed = {}
        for _, run in feature_report.runs(base, platform):
            for case, verdict in run.get("cases", {}).items():
                group, _, name = case.partition("/")
                if group == "test262-numeric":
                    if name in observed or name not in numeric:
                        raise ValueError(f"duplicate or unexpected numeric guest case {name}")
                    observed[name] = verdict is True and "error" not in run
        rows[platform] = sorted(name for name in numeric if not observed.get(name))
    return rows


def summarize(jobs, root, build, cells, programs_report=None):
    pins, pending, numeric = check_plans()
    results, refusals = reference_results(root, build, pins)
    coverage = {"build": build, "targets": sorted(TARGETS), "languages": {},
                "projection_missing": projection_results(jobs, numeric)}
    lines = ["## Native coverage by language", "",
             "Feature counts are guest runs of small examples. Upstream counts use original tests. "
             "A missing, skipped or timed-out assignment fails the required set.", "",
             "| Language | Feature passes / assigned | Pending examples | Upstream passes / assigned | "
             "Excluded | Pending upstream | Release |", "|---|---:|---:|---:|---:|---:|---|"]
    failures = sum(map(len, coverage["projection_missing"].values()))
    for language, plan in PLANS.items():
        counts = Counter()
        details = {}
        for suite, policy in plan["suites"].items():
            key = language, suite
            stats = suite_results(policy, results.get(key, {}), refusals.get(key, {}))
            stats["pending"] = pending[key]
            problems = {target: [name for name, targets in policy["required"].items()
                                 if target in targets and results.get(key, {}).get((name, target)) is not True]
                        for target in cases.TARGETS}
            details[suite] = {"pin": pins[suite], "counts": dict(stats),
                              "missing_or_failed": {t: names for t, names in problems.items() if names}}
            counts.update(stats)
        required = {test: ("OK" if group == "scalar" else "M")
                    for group in ACTIVE for test in plan["profiles"][group]}
        assigned = len(required) * len(TARGETS)
        missing = {}
        for platform in cases.TARGETS:
            failed = [test for test in sorted(required)
                      if cells.get((language + "/" + test, platform)) != required[test]]
            if failed:
                missing[platform] = failed
        lost = sum(map(len, missing.values()))
        remaining = len(plan["profiles"]["not_yet"])
        errors = lost + counts["missing_or_failed"] + counts["unverified_exclusions"]
        complete = not (errors or remaining or counts["pending"])
        failures += errors
        coverage["languages"][language] = {
            "complete": complete, "suites": details, "assigned": assigned, "passed": assigned-lost,
            "missing_or_failed": missing, "pending_examples": plan["profiles"]["not_yet"],
        }
        lines.append(f"| {language} | {assigned-lost}/{assigned} | {remaining} | "
                     f"{counts['passed']}/{counts['assignments']} | {counts['exclusions']} | "
                     f"{counts['pending']} | {'Ready' if complete else 'Open'} |")
    total = len(numeric) * len(TARGETS)
    lost = sum(map(len, coverage["projection_missing"].values()))
    lines.extend(["", f"Test262 numeric adapter passed {total-lost}/{total} guest assignments "
                  f"({len(numeric)} files, {sum(numeric.values()):,} assertions per console, zero reviewed exclusions).", ""])
    lines.append("### Original scripts by console")
    lines.extend(["", "| Language and suite | " + " | ".join(p.upper() for p in cases.TARGETS) + " |",
                  "|---|" + "---:|" * len(cases.TARGETS)])
    for language, plan in PLANS.items():
        for suite, policy in plan["suites"].items():
            if not policy["required"]:
                continue
            row = []
            for platform in cases.TARGETS:
                selected = [k for k, targets in policy["required"].items() if platform in targets]
                passed = sum(results.get((language, suite), {}).get((k, platform)) is True for k in selected)
                row.append(f"{passed}/{len(selected)}" if selected else "—")
            lines.append(f"| {language} / {suite} | " + " | ".join(row) + " |")
    lines.append("")
    if programs_report:
        # Standalone dynamic-tier evidence per operation group, from programs.py --json.
        import programs
        capabilities = programs.read_capabilities(programs_report)
        for language, groups in capabilities.items():
            coverage["languages"][language]["capabilities"] = groups
        lines.extend(programs.capability_table(capabilities))
    coverage["failures"] = failures
    return coverage, "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path)
    parser.add_argument("--build")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--matrix", action="store_true", help="include the full console matrix")
    parser.add_argument("--programs", type=Path, help="programs.py --json report to merge as capabilities")
    parser.add_argument("--release", action="store_true", help="also fail for any pending coverage")
    args = parser.parse_args()
    if not args.artifacts:
        if args.release or args.out or args.matrix or args.programs:
            parser.error("--release, --matrix, --programs and --out require --artifacts")
        check_plans()
        return
    if not args.build:
        parser.error("--artifacts requires --build")
    jobs = {p: (args.artifacts / ("emulator-" + p) / "consoles",
                args.artifacts / ("emulator-" + p) / "features") for p in cases.TARGETS}
    evidence = feature_report.collect(jobs)
    cells, _ = evidence
    report, markdown = summarize(jobs, args.artifacts, args.build, cells, args.programs)
    report["hardware"] = hardware.collect(args.artifacts, args.build)
    print(markdown)
    if args.matrix:
        import matrix
        print(matrix.artifacts(args.artifacts, evidence, report["hardware"]))
    if args.out:
        args.out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if (report["failures"] or report["hardware"]["errors"] or args.release and (
            not report["hardware"]["complete"] or not all(s["complete"] for s in report["languages"].values()))):
        raise SystemExit("Required evidence is missing or the release gate is still open")


if __name__ == "__main__":
    main()
