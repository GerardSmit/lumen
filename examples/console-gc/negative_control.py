"""Verify that every selected guest reports exactly the injected failure."""
import argparse
import json
from pathlib import Path
import subprocess
import sys

import results
import run_tests

HERE = Path(__file__).resolve().parent


def verify(platforms, status, report, extras=None):
    if (status != 1 or set(report["runs"]) != set(platforms) or
            report["total"]["failed"] != len(platforms) or report["total"]["errors"]):
        raise ValueError("expected exactly one guest failure per machine and no driver errors")
    for platform in platforms:
        guest = report["runs"][platform]
        target = "sdk/borrowed-bytes" if extras else "gc/native-lifetimes"
        expected = {name: name != target for name in results.probes(platform) + (extras or [])}
        if target not in expected:
            raise ValueError(f"{platform}: missing fault case {target}")
        if guest.get("first_error") != 254 or guest.get("cases") != expected:
            raise ValueError(f"{platform}: expected only {target} to fail with code 254")


def optional_symbol(name):
    if name.startswith(("lumen_math_", "lumen_v1_", "lumen_trap", "lumen_set_trap_", "lumen_packet_")):
        return True
    # Cover private driver code as well as C wrappers. The rustc symbols
    # include length-prefixed component names with both supported manglings.
    if "8portable7package" in name or "8portable7Program" in name:
        return True
    return "7managed6resume" in name and any(part in name for part in ("5drive", "10last_owner", "7enqueue"))


def check_minimal_image(path, allowed=()):
    """Each control must retain only its declared optional runtime services."""
    from elftools.elf.elffile import ELFFile

    with path.open("rb") as f:
        symtab = ELFFile(f).get_section_by_name(".symtab")
        if not symtab:
            raise ValueError(f"{path}: missing link symbols")
        unused = sorted(s.name for s in symtab.iter_symbols()
                        if s.name not in allowed and optional_symbol(s.name))
    if unused:
        raise ValueError(f"{path}: unused runtime services retained: {unused}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=HERE / "target",
                        help="location of existing archives, writes results in the negative subdirectory")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--only", choices=run_tests.DEFAULTS, nargs="+", default=["ds"])
    group.add_argument("--all", action="store_true", help="check the failure path on every machine")
    parser.add_argument("--config", type=Path, help="emulator command overrides")
    parser.add_argument("--interop", type=Path, help="corrupt only the final SDK length result")
    parser.add_argument("--timeout", type=int, default=90, help="seconds per emulator")
    args = parser.parse_args()
    if args.timeout < 1:
        parser.error("--timeout must be positive")
    platforms = list(run_tests.DEFAULTS) if args.all else list(dict.fromkeys(args.only))
    base = args.target_dir.resolve()
    out = base / ("negative-sdk" if args.interop else "negative")
    extra = ["--cases", args.interop] if args.interop else []
    _, names = results.expected(args.interop)
    if args.interop and "sdk/borrowed-bytes" not in names:
        parser.error("--interop requires the SDK boundary fixture")
    out.mkdir(parents=True, exist_ok=True)
    for name in ("summary.json", "junit.xml"):
        (out / name).unlink(missing_ok=True)
    for platform in platforms:
        subprocess.run([sys.executable, "-B", HERE / "sdk.py", "--target-dir", out,
                        "--archive-dir", base, "--tests", "--negative-control", *extra, platform],
                       check=True, timeout=300)
        if not args.interop:
            check_minimal_image(out / "tests" / platform / "lumen.elf")
    config = ["--config", str(args.config)] if args.config else []
    status = run_tests.main(["--target-dir", str(out), "--out", str(out), "--only", *platforms,
                             "--timeout", str(args.timeout), *config])
    report = json.loads((out / "summary.json").read_text(encoding="utf-8"))
    try:
        verify(platforms, status, report, names)
    except ValueError as err:
        raise SystemExit(str(err)) from err
    print("Negative control passed. Detected the injected failure on", ", ".join(platforms))


if __name__ == "__main__":
    main()
