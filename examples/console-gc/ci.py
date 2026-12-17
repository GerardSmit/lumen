"""Build test images and run the same suite on the requested consoles.

Run on a provisioned build machine. For existing test images use run_tests.py.
See TESTING.md for toolchains, emulator drivers and examples.
"""
import argparse
import console_targets
import json
import os
from pathlib import Path
import subprocess
import sys

import results
import run_tests

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
LANGUAGES = "js,py,luau,gdscript,pascal,cil,typed"
TEST262_DIRS = ["annexB", "built-ins", "harness", "intl402", "language", "staging"]


def run(*cmd, timeout=1800, env=None, cwd=None):
    print("+", *cmd, flush=True)
    subprocess.run(cmd, check=True, env=env, cwd=cwd, timeout=timeout)


def script(file, *args):
    run(sys.executable, "-B", HERE / file, *args)


def run_cases(base, archive, platforms, timeout, flags, config=None):
    """Boot prepared case batches against archives that already exist."""
    flags = [*flags, *(["--config", config] if config else [])]
    script("ci.py", "--target-dir", base, "--only", *platforms, "--archive-dir", archive,
           "--timeout", str(timeout), *flags)


def host_tool(base, name, *features, fast=False):
    profile = ["--profile", "fast"] if fast else []
    run("cargo", "build", "--locked", "--manifest-path", REPO / "Cargo.toml",
        "--target-dir", base / "host", "-p", name, *profile, *features, timeout=3600)
    return base / "host" / ("fast" if fast else "debug") / (name + (".exe" if os.name == "nt" else ""))


def verify_hosted(summary, exported):
    # The hosted runner can exit successfully even if an individual test
    # failed. It must account for the exact inventory seen by the adapter.
    counts = summary["total"]
    expected = len(exported["cases"]) + len(exported["skipped"])
    if (summary["targets"] != TEST262_DIRS or not expected or
            any(type(counts[k]) is not int or counts[k] < 0 for k in ("pass", "fail", "skip")) or
            counts["pass"] + counts["fail"] + counts["skip"] != expected):
        raise ValueError(f"hosted Test262 result {counts} does not cover the {expected} inputs")
    if counts["fail"] or not counts["pass"]:
        raise ValueError(f"hosted Test262 failures: {counts}")


def run_hosted(args, base):
    out = base / "reports/hosted"
    out.mkdir(parents=True, exist_ok=True)
    path = out / "test262-report/summary.json"
    path.unlink(missing_ok=True)
    env = dict(os.environ, TEST262=str(args.test262.resolve()))
    env.setdefault("T262_WORKERS", "2")
    env.setdefault("T262_TIMEOUT_SECS", "180")
    env.setdefault("T262_SAMPLES", "1")
    run(args.test262_runner, *TEST262_DIRS, cwd=out, env=env, timeout=4800)
    summary = json.loads(path.read_text(encoding="utf-8"))
    exported = json.loads((base / "test262/suite.json").read_text(encoding="utf-8"))
    verify_hosted(summary, exported)
    print("Hosted Test262", summary["total"], path, flush=True)


def prepare(args, base, platforms):
    if not args.from_archives or not (args.gc_only or args.cases):
        extra = {"number-map": "llvm-number-map", "array-sum": "llvm-linq",
                 "calls": "llvm-control", "suspension": "llvm-delegation",
                 "integer-output": "llvm-output,llvm-fnptr,llvm-stream", "ecma-math": "llvm-builtins,llvm-script",
                 "dynamic": "llvm-dynamic", "dynamic-codecs": "llvm-dynamic", "dynamic-compress": "llvm-dynamic", "dynamic-digest": "llvm-dynamic", "dynamic-decimal": "llvm-dynamic"}
        backends = list(dict.fromkeys(extra[s] for s in extra if s in args.services))
        if set(args.services) & {"storage", "managed"} and not set(args.services) & {"calls", "suspension"}:
            backends.append("llvm-managed")
        backend = ",".join(backends) or "llvm"
        lumen = args.lumen or host_tool(base, "lumen-cli", "--no-default-features",
                                        "--features", f"{LANGUAGES},{backend}")
    if not args.from_archives:
        common = ["--target-dir", base, "--lumen", lumen]
        common.extend("--" + name for name in args.services)
        normal = [p for p in platforms if p != "md"]
        if normal:
            script("check.py", *common, "--client", "--only", *normal)
        if "md" in platforms:
            script("m68000.py", *common)
    if args.gc_only or args.cases:
        return args.cases or [None]
    suites = args.suite or [HERE / "cases/suite.json"]
    if not args.suite:
        run("dotnet", "build", HERE / "csharp/Scene.csproj", "-c", "Release", "-v:q", timeout=300)
    if args.test262:
        features = "console,lumen-js/gc-minimal" if args.hosted_test262 else "console"
        runner = args.test262_runner or host_tool(base, "test262-runner", "--features", features,
                                                 fast=args.hosted_test262)
        args.test262_runner = runner.resolve()
        folder = base / "test262"
        run(runner, "--console-cases", folder, *TEST262_DIRS,
            env=dict(os.environ, TEST262=str(args.test262.resolve())))
        exported = folder / "suite.json"
        from conformance import check_projection
        check_projection(json.loads(exported.read_text(encoding="utf-8")))
        suites.append(exported)
    count = sum(len(json.loads(path.read_text(encoding="utf-8"))["cases"]) for path in suites)
    if not count:
        raise ValueError("no supplied test cases")
    batches = []
    for index in range(1, (count + 59) // 60 + 1):
        folder = base / f"cases-{index}"
        sources = [arg for path in suites for arg in ("--suite", path)]
        script("cases.py", "--out", folder, "--lumen", lumen, *sources, "--shard", str(index),
               "--only", *platforms)
        batches.append(folder)
    return batches


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=HERE / "target")
    parser.add_argument("--only", choices=run_tests.DEFAULTS, nargs="+", default=list(run_tests.DEFAULTS))
    parser.add_argument("--lumen", type=Path, help="existing lumen-cli with all required frontends")
    parser.add_argument("--config", type=Path, help="emulator command overrides passed to run_tests.py")
    parser.add_argument("--timeout", type=int, default=90, help="seconds per emulator")
    parser.add_argument("--from-archives", action="store_true", help="reuse --client archives")
    parser.add_argument("--archive-dir", type=Path,
                        help="read existing --client archives here, keeping images and reports in --target-dir")
    console_targets.service_options(parser)
    parser.add_argument("--gc-only", action="store_true", help="run only the built-in GC workloads")
    parser.add_argument("--cases", action="append", type=Path,
                        help="reuse generated native case objects, repeat in batch order")
    parser.add_argument("--suite", action="append", type=Path, help="replace default language suite, repeatable")
    parser.add_argument("--test262", type=Path, help="also export numeric checks from a Test262 checkout")
    parser.add_argument("--test262-runner", type=Path, help="existing runner built with --features console")
    parser.add_argument("--hosted-test262", action="store_true",
                        help="also run the complete Test262 inventory in the hosted VM")
    parser.add_argument("--fail-on-skip", action="store_true")
    args = parser.parse_args()
    if args.archive_dir:
        args.from_archives = True
    if args.timeout < 1:
        parser.error("--timeout must be positive")
    if sum(map(bool, (args.gc_only, args.cases, args.suite or args.test262))) > 1:
        parser.error("select either --gc-only, --cases, or a set of source suites")
    if (args.test262_runner or args.hosted_test262) and not args.test262:
        parser.error("--test262-runner and --hosted-test262 require --test262")
    platforms = list(dict.fromkeys(args.only))
    base = args.target_dir.resolve()
    reports = base / "reports"
    reports.mkdir(parents=True, exist_ok=True)
    try:
        images = base / "tests"
        images.mkdir(parents=True, exist_ok=True)
        index_file = images / "index.json"
        # Refuse to replay a partially built set if compilation stops.
        index_file.write_text("[]\n", encoding="utf-8")
        batches = prepare(args, base, platforms)
        plan = [results.expected(batch) for batch in batches]
        if len(plan) > 1:
            results.check_plan(plan)
        for index, batch in enumerate(batches, start=1):
            flags = ["--target-dir", str(base)]
            if args.archive_dir:
                flags += ["--archive-dir", str(args.archive_dir.resolve())]
            if batch:
                flags += ["--cases", str(batch)]
            if len(plan) > 1:
                flags += ["--batch", str(index)]
            for platform in platforms:
                script("sdk.py", *flags, "--tests", platform)
        if len(plan) > 1:
            index_file.write_text(json.dumps(plan, indent=2) + "\n", encoding="utf-8")
        else:
            index_file.unlink(missing_ok=True)
        opts = ["--config", str(args.config)] if args.config else []
        if args.fail_on_skip:
            opts.append("--fail-on-skip")
        for batch in batches:
            if batch:
                opts += ["--cases", str(batch)]
        status = run_tests.main(["--target-dir", str(base), "--only", *platforms,
                                 "--timeout", str(args.timeout), "--out", str(reports), *opts])
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as err:
        if images.is_dir():
            (images / "index.json").write_text("[]\n", encoding="utf-8")
        run_tests.write_reports(reports, {"build": {"error": str(err), "seconds": 0}})
        print(f"Console build failed: {err}", file=sys.stderr)
        return 2
    if args.hosted_test262:
        try:
            run_hosted(args, base)
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as err:
            print(f"Hosted Test262 failed: {err}", file=sys.stderr)
            return 2
    return status


if __name__ == "__main__":
    sys.exit(main())
