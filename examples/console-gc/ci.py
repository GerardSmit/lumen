"""Build test images and run them on the requested consoles.

Without --cases the images hold the GC workloads of the runtime. With --cases they also hold the
prepared batches of another script. Run on a provisioned build machine. For existing test images
use run_tests.py. See TESTING.md for toolchains, emulator drivers and examples.
"""
import argparse
import console_targets
import json
from pathlib import Path
import subprocess
import sys

import results
import run_tests

HERE = Path(__file__).resolve().parent


def run(*cmd, timeout=1800):
    print("+", *cmd, flush=True)
    subprocess.run(cmd, check=True, timeout=timeout)


def script(file, *args):
    run(sys.executable, "-B", HERE / file, *args)


def run_cases(base, archive, platforms, timeout, flags, config=None):
    """Boot prepared case batches against archives that already exist."""
    flags = [*flags, *(["--config", config] if config else [])]
    script("ci.py", "--target-dir", base, "--only", *platforms, "--archive-dir", archive,
           "--timeout", str(timeout), *flags)


def prepare(args, base, platforms):
    """Build the archives unless they exist. Returns the batches to link, or [None]."""
    if not args.archive_dir:
        common = ["--target-dir", base, "--compiler", args.compiler.resolve()]
        common.extend("--" + name for name in args.services)
        normal = [p for p in platforms if p != "md"]
        if normal:
            script("check.py", *common, "--client", "--only", *normal)
        if "md" in platforms:
            script("m68000.py", *common)
    return args.cases or [None]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=HERE / "target")
    parser.add_argument("--only", choices=run_tests.DEFAULTS, nargs="+", default=list(run_tests.DEFAULTS))
    parser.add_argument("--compiler", type=Path, help="the console_contract example (required to build archives)")
    parser.add_argument("--config", type=Path, help="emulator command overrides passed to run_tests.py")
    parser.add_argument("--timeout", type=int, default=90, help="seconds per emulator")
    parser.add_argument("--archive-dir", type=Path,
                        help="use the archives in this directory and build none")
    console_targets.service_options(parser)
    parser.add_argument("--cases", action="append", type=Path,
                        help="also run this prepared batch, repeat in batch order")
    parser.add_argument("--fail-on-skip", action="store_true")
    args = parser.parse_args()
    if not args.archive_dir and not args.compiler:
        parser.error("--compiler is required to build archives, or select existing ones with --archive-dir")
    if args.timeout < 1:
        parser.error("--timeout must be positive")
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
    return status


if __name__ == "__main__":
    sys.exit(main())
