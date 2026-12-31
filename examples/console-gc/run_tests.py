"""Run console test images with a hard timeout and emit JSON and JUnit results."""
import argparse
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET

import emulators
import results

from console_targets import CATALOG

HERE = Path(__file__).resolve().parent
DEFAULTS = {name: config["emulator"] for name, config in CATALOG.items()}


def run_guest(platform, cfg, folder, report, timeout, manifest):
    # A previous emulator log, profile, screenshot or guest.json can never
    # satisfy the new invocation, even when re-running the same test image.
    def run():
        output = Path(tempfile.mkdtemp(prefix=platform + "-", dir=report))
        # Keep cache writes on the local filesystem even if the build outputs
        # are on a Windows mount. XDG_RUNTIME_DIR needs private permissions.
        with tempfile.TemporaryDirectory(prefix="lumen-guest-") as home:
            return run_isolated(cfg, platform, folder, timeout, manifest, output, Path(home))

    try:
        return run()
    except emulators.NotStarted as err:
        # No guest code ran, so this says nothing about the image.
        print(f"{platform}: {err}, starting it once more", flush=True)
        return run()


def run_isolated(cfg, platform, folder, timeout, manifest, output, profile):
    env = dict(os.environ, HOME=str(profile), USERPROFILE=str(profile),
               XDG_CONFIG_HOME=str(profile / ".config"), XDG_CACHE_HOME=str(profile / ".cache"),
               XDG_DATA_HOME=str(profile / ".local/share"), XDG_RUNTIME_DIR=str(profile),
               PYTHONDONTWRITEBYTECODE="1")
    if os.name == "nt":
        env.update(APPDATA=str(profile), LOCALAPPDATA=str(profile))
    job = profile / "job.json"
    job.write_text(json.dumps({"driver": cfg, "platform": platform, "folder": str(folder),
                               "output": str(output), "timeout": timeout}), encoding="utf-8")
    cmd = [sys.executable, "-B", str(HERE / "emulators.py"), str(job)]
    if cfg["kind"] == "window":
        # Capture only the new emulator's virtual display. Never capture the
        # user's desktop. Use the log driver on hosts without Xvfb.
        w, h = cfg["size"]
        env.pop("WAYLAND_DISPLAY", None)
        env.pop("DISPLAY", None)
        env.update(SDL_VIDEODRIVER="x11", SDL_VIDEO_DRIVER="x11", QT_QPA_PLATFORM="xcb",
                   SDL_AUDIODRIVER="dummy", SDL_AUDIO_DRIVER="dummy", LIBGL_ALWAYS_SOFTWARE="1")
        cmd = ["xvfb-run", "-a", "-s", f"-screen 0 {int(w)}x{int(h)}x24", *cmd]
    extra = cfg.get("env", {})
    reserved = {"HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "DISPLAY", "WAYLAND_DISPLAY",
                "XDG_DATA_HOME", "XDG_RUNTIME_DIR", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"}
    if not isinstance(extra, dict) or not all(isinstance(v, str) for v in extra.values()):
        raise ValueError("driver env must map names to strings")
    if reserved.intersection(k.upper() for k in extra):
        raise ValueError("use the isolated driver profile and display")
    env.update(extra)
    log = output / "runner.log"
    with log.open("wb") as stream:
        worker = subprocess.Popen(cmd, cwd=profile, env=env, stdout=stream, stderr=subprocess.STDOUT,
                                  start_new_session=os.name == "posix")
        try:
            status = worker.wait(timeout=timeout + 10)
        finally:
            if worker.poll() is None:
                if os.name == "posix":
                    os.killpg(worker.pid, signal.SIGKILL)
                else:
                    worker.kill()
                worker.wait(timeout=5)
    if status == emulators.NOT_STARTED:
        raise emulators.NotStarted(f"the emulator did not start the guest, see {log}")
    if status:
        detail = log.read_text(encoding="utf-8", errors="replace").strip().splitlines()
        raise RuntimeError(f"driver exited {status}, see {log}. " + (detail[-1] if detail else ""))
    guest = json.loads((output / "guest.json").read_text(encoding="utf-8"))
    result = results.validate(bytes.fromhex(guest["record"]), manifest)
    if result is None:
        raise ValueError(f"{platform}: invalid guest record")
    if "expected_site" in manifest and result["first_error"] == 0:
        import symbolize
        result["site"] = symbolize.verify(folder, manifest, result)
    return dict(result, channel=guest["channel"], directory=output.name, id=manifest["id"],
                sha256=manifest["sha256"], batch=manifest.get("batch", {}))


def write_reports(dest, runs):
    failures = errors = tests = skipped = 0
    root = ET.Element("testsuites", name="Lumen console tests")
    for platform, run in runs.items():
        suite = ET.SubElement(root, "testsuite", name=platform, time=f"{run['seconds']:.3f}")
        bad = 0
        if "error" in run:
            case = ET.SubElement(suite, "testcase", classname=platform, name="emulator")
            ET.SubElement(case, "error", message=run["error"])
            errors += 1
        else:
            for name, passed in run["cases"].items():
                case = ET.SubElement(suite, "testcase", classname=platform, name=name)
                if not passed:
                    message = f"guest code {run['first_error']}" if not bad else "case did not pass"
                    ET.SubElement(case, "failure", message=message)
                    bad += 1
            for index, (reason, count) in enumerate(run["batch"].get("unsupported", {}).items()):
                case = ET.SubElement(suite, "testcase", classname=platform, name=f"unsupported-group-{index}")
                ET.SubElement(case, "skipped", message=f"{count} input files: {reason}")
        skip = len(run.get("batch", {}).get("unsupported", {}))
        suite.attrib.update(tests=str(len(suite)), errors=str(int("error" in run)),
                            failures=str(bad), skipped=str(skip))
        failures += bad
        tests += len(suite)
        skipped += skip
    root.attrib.update(tests=str(tests), failures=str(failures), errors=str(errors), skipped=str(skipped))
    ET.indent(root)
    ET.ElementTree(root).write(dest / "junit.xml", encoding="utf-8", xml_declaration=True)
    total = {"passed": tests - failures - errors - skipped, "failed": failures,
             "errors": errors, "skipped_groups": skipped}
    (dest / "summary.json").write_text(json.dumps({"total": total, "runs": runs}, indent=2)
                                       + "\n", encoding="utf-8")
    return total


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=HERE / "target",
                        help="read test images from DIR/tests/PLATFORM")
    parser.add_argument("--only", choices=DEFAULTS, nargs="+", default=list(DEFAULTS))
    parser.add_argument("--config", type=Path, help="override emulator paths or settings with JSON")
    parser.add_argument("--cases", action="append", type=Path,
                        help="require this exact cases.py batch on every target, repeat in order")
    parser.add_argument("--out", type=Path, help="report and diagnostic directory")
    parser.add_argument("--timeout", type=int, default=90, help="seconds per emulator, plus 10 for shutdown")
    parser.add_argument("--fail-on-skip", action="store_true")
    args = parser.parse_args(argv)
    if args.timeout < 1:
        parser.error("--timeout must be positive")
    base = args.target_dir.resolve()
    out = args.out.resolve() if args.out else base / "reports"
    out.mkdir(parents=True, exist_ok=True)
    runs = {}
    errors = (OSError, ValueError, KeyError, TypeError, RuntimeError, subprocess.SubprocessError)
    drivers = {key: DEFAULTS[value.get("same_as", key)].copy() for key, value in DEFAULTS.items()}
    try:
        if args.config:
            config = json.loads(args.config.read_text(encoding="utf-8"))
            if not isinstance(config, dict):
                raise ValueError("expected an emulator config object")
            for key, overrides in config.items():
                if key not in drivers or not isinstance(overrides, dict):
                    raise ValueError(f"invalid emulator config for {key}")
                drivers[key].update(overrides)
        requested = [results.expected(path) for path in args.cases] if args.cases else None
        plan = results.image_plan(base, requested)
    except errors as err:
        write_reports(out, {"config": {"error": str(err), "seconds": 0}})
        parser.error(str(err))
    for i, expected in enumerate(plan, start=1):
        prefix = f"batch-{i}/" if len(plan) > 1 else ""
        images = base / "tests" / prefix
        for platform in dict.fromkeys(args.only):
            start = time.monotonic()
            try:
                folder = images / platform
                manifest, _ = results.load(folder, platform)
                batch = manifest["batch"], manifest["cases"][len(results.probes(platform)):]
                if expected is not None and batch != expected:
                    raise ValueError("image has different test cases or suite identity")
                expected = batch
                run = run_guest(platform, drivers[platform], folder, out, args.timeout, manifest)
                for name, ok in run["cases"].items():
                    print(f"{prefix}{platform:<4} {'PASS' if ok else 'FAIL'} {name} ({run['channel']})", flush=True)
                if run["first_error"]:
                    print(f"{prefix}{platform:<4} first failure code {run['first_error']}", flush=True)
                omitted = sum(run["batch"].get("unsupported", {}).values())
                if omitted:
                    print(f"{prefix}{platform:<4} SKIP {omitted} unsupported input files", flush=True)
            except errors as err:
                print(f"{prefix}{platform:<4} ERROR {err}", file=sys.stderr, flush=True)
                run = {"error": str(err)}
            runs[prefix + platform] = dict(run, seconds=round(time.monotonic() - start, 3))
            # Keep completed tests even if a later driver hangs or CI cancels the job.
            total = write_reports(out, runs)
    print(total, out / "junit.xml")
    return int(bool(total["failed"] or total["errors"] or (args.fail_on_skip and total["skipped_groups"])))


if __name__ == "__main__":
    sys.exit(main())
