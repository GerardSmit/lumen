"""Verify that every selected guest reports exactly the injected failure."""
import argparse
import json
from pathlib import Path
import subprocess
import sys

import results
import run_tests

HERE = Path(__file__).resolve().parent


def verify(platforms, status, report):
    if (status != 1 or set(report["runs"]) != set(platforms) or
            report["total"]["failed"] != len(platforms) or report["total"]["errors"]):
        raise ValueError("expected exactly one guest failure per machine and no driver errors")
    for platform in platforms:
        guest = report["runs"][platform]
        expected = {name: index != 0 for index, name in enumerate(results.probes(platform))}
        if guest.get("first_error") != 254 or guest.get("cases") != expected:
            raise ValueError(f"{platform}: expected only gc/native-lifetimes to fail with code 254")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=HERE / "target",
                        help="location of existing archives, writes results in the negative subdirectory")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--only", choices=run_tests.DEFAULTS, nargs="+", default=["ds"])
    group.add_argument("--all", action="store_true", help="check the failure path on every machine")
    parser.add_argument("--config", type=Path, help="emulator command overrides")
    parser.add_argument("--timeout", type=int, default=90, help="seconds per emulator")
    args = parser.parse_args()
    if args.timeout < 1:
        parser.error("--timeout must be positive")
    platforms = list(run_tests.DEFAULTS) if args.all else list(dict.fromkeys(args.only))
    base = args.target_dir.resolve()
    out = base / "negative"
    out.mkdir(parents=True, exist_ok=True)
    for name in ("summary.json", "junit.xml"):
        (out / name).unlink(missing_ok=True)
    for platform in platforms:
        subprocess.run([sys.executable, "-B", HERE / "sdk.py", "--target-dir", out,
                        "--archive-dir", base, "--tests", "--negative-control", platform],
                       check=True, timeout=300)
    config = ["--config", str(args.config)] if args.config else []
    status = run_tests.main(["--target-dir", str(out), "--out", str(out), "--only", *platforms,
                             "--timeout", str(args.timeout), *config])
    report = json.loads((out / "summary.json").read_text(encoding="utf-8"))
    try:
        verify(platforms, status, report)
    except ValueError as err:
        raise SystemExit(str(err)) from err
    print("Negative control passed. Detected the injected failure on", ", ".join(platforms))


if __name__ == "__main__":
    main()
