"""Package linked console tests and check separately supplied physical captures."""
import argparse
from datetime import datetime
import json
from pathlib import Path
import re
import shutil

from baseline import SUITES, assigned, digest
from console_targets import CATALOG
from interop import CHECKS
import originals
import results
from suite_inventory import read

PHASES = {3: ("interop",), 5: ("storage",), 6: ("calls",), 7: ("suspension",),
          8: ("features", "conformance")}
FAMILIES = ({"ds"}, {"md"}, {"gc", "wii", "wiiu"}, {"psx", "psp", "n64"})
METRICS = ("stage", "peak_requested", "stack_touched", "probe", "finish", "frame")
LINE = re.compile(r"([A-Z]) ([0-9A-Fa-f]{8}) ([A-Z]) ([0-9A-Fa-f]{8})")


def suites(platform, phase):
    if phase == 9:
        return [s for s in SUITES if s != "managed" or platform in {"ds", "gc"}]
    return [s for n in PHASES if n <= phase for s in PHASES[n]]


def write(path, data):
    path.write_text(json.dumps(data, indent=2, allow_nan=False) + "\n", encoding="utf-8")


def selected(root, platform, phase):
    """Select all batches, preserving the same ordered index as the emulator."""
    for suite in suites(platform, phase):
        base = root / suite
        plan = results.image_plan(base, None)
        if suite == "conformance":
            originals_plan = list(originals.selection(platform).items())
            if len(plan) != len(originals_plan):
                raise ValueError(f"{platform}: incomplete original language plan")
        seen = []
        for n, item in enumerate(plan, 1):
            key = f"batch-{n}/{platform}" if len(plan) > 1 else platform
            manifest, image = results.load(base / "tests" / key, platform)
            batch = manifest["batch"]
            names = manifest["cases"]
            if (image.name != CATALOG[platform]["image"] or manifest.get("negative_control")
                    or batch["shards"] != len(plan) or batch["shard"] != n
                    or item and (batch != item[0] or names != results.probes(platform) + item[1])):
                raise ValueError(f"{suite}/{key}: wrong image, case count or batch index")
            if suite == "interop":
                if manifest.get("device") is not True or names != results.probes(platform) + CHECKS:
                    raise ValueError(f"{key}: rebuild interop with --device and --device-metrics")
            elif manifest.get("device") or len(names) <= len(results.probes(platform)):
                raise ValueError(f"{suite}/{key}: missing suite or unexpected device fixture")
            if suite == "conformance":
                label, spec = originals_plan[n - 1]
                expected = [name for name, *_ in originals.rows(label, spec)]
                if names != results.probes(platform) + expected or batch["checks"] != originals.checks(label, spec):
                    raise ValueError(f"{platform}: incomplete original batch {label}")
            seen.extend(names[len(results.probes(platform)):])
            yield suite, key, manifest, image
        if suite in ("storage", "calls", "suspension", "features"):
            require_assignments(suite, seen)


def require_assignments(suite, seen):
    """A useful partial emulator result cannot qualify a device image set."""
    required, controls = assigned(suite)
    if len(seen) != len(set(seen)) or not (required | controls) <= set(seen):
        raise ValueError(f"{suite}: incomplete or repeated hardware preflight cases")


def identify(root, platform, phase, build):
    if not build.strip():
        raise ValueError("a nonempty build ID is required")
    images = []
    for suite, key, manifest, image in selected(root, platform, phase):
        folder = image.parent
        compiler = (folder / "sdk-compiler.txt").read_text(encoding="utf-8").strip()
        if not compiler:
            raise ValueError("missing SDK compiler version")
        images.append(dict(suite=suite, key=key, id=manifest["id"], image=image.name,
                           sha256=manifest["sha256"], compiler=compiler,
                           manifest=digest(folder / "manifest.json"),
                           elf=digest(folder / "lumen.elf"), map=digest(folder / "lumen.map")))
    return dict(version=1, build=build, platform=platform, phase=phase, images=images)


def template(plan):
    return {**{k: plan[k] for k in ("version", "build", "platform", "phase")},
            "physical_device": False, "model": "", "loader": "", "sdk": "",
            "captured_at": "", "ticks_per_second": None,
            "runs": {i["suite"] + "/" + i["key"]: {
                "sha256": i["sha256"], "evidence": "", "crop": None,
                **({"lines": []} if i["suite"] == "interop" else {})} for i in plan["images"]}}


def pack(root, dest, platform, phase, build):
    """Copy the binaries that actually booted. Do not copy emulator verdicts."""
    plan = identify(root, platform, phase, build)
    if phase >= 8 and not originals.complete(root / "conformance", platform, build):
        raise ValueError(f"{platform}: missing successful original language preflight")
    checked = []
    for entry in plan["images"]:
        suite, key = entry["suite"], entry["key"]
        base = root / suite
        summary = read(base / "reports" / "summary.json")
        run = summary["runs"][key]
        manifest, image, verdict = results.linked(base, key, platform, run)
        if manifest["sha256"] != entry["sha256"] or not all(verdict["cases"].values()):
            raise ValueError(f"{suite}/{key}: no successful emulator preflight")
        checked.append((suite, key, image))
    dest.mkdir(exist_ok=False, parents=True)
    for suite, key, image in checked:
        base = root / suite
        target = dest / suite / "tests" / key
        target.mkdir(exist_ok=False, parents=True)
        for name in (image.name, "manifest.json", "sdk-compiler.txt", "lumen.map", "lumen.elf"):
            shutil.copyfile(image.parent / name, target / name)
        index = base / "tests/index.json"
        if index.exists() and not (dest / suite / "tests/index.json").exists():
            shutil.copyfile(index, dest / suite / "tests/index.json")
    if identify(dest, platform, phase, build) != plan:
        raise ValueError("source artifacts changed while copying images")
    write(dest / "plan.json", plan)
    write(dest / "capture.template.json", template(plan))
    return plan


def readings(lines, guest_id, platform):
    """Validate the four hexadecimal lines displayed below the grid."""
    if not isinstance(lines, list) or len(lines) != 4:
        raise ValueError("expected four measurement lines")
    words = []
    for labels, line in zip(("IT", "MS", "PF", "DC"), lines, strict=True):
        m = LINE.fullmatch(line.strip())
        if not m or m[1] + m[3] != labels:
            raise ValueError("unexpected device measurement labels")
        words.extend(int(m[i], 16) for i in (2, 4))
    checksum = 0
    for value in words:
        checksum ^= value
    if checksum or words[0] != int(guest_id, 16):
        raise ValueError("wrong hardware image ID or metric checksum")
    stats = dict(zip(METRICS, words[1:7], strict=True))
    slab = CATALOG[platform]["slab_bytes"]
    if (not 0 < stats["stack_touched"] <= 8192 - 256 or not slab <= stats["peak_requested"] <= slab + 4096
            or not stats["stage"] or max(stats["probe"], stats["finish"]) > stats["frame"]
            or stats["frame"] > stats["stage"]):
        raise ValueError("invalid stack, arena or clock reading")
    return stats


def attachment(root, name):
    """Evidence must be a separate capture supplied by the device operator."""
    base = (root / "evidence").resolve()
    path = (base / name).resolve()
    if (not base.is_relative_to(root.resolve()) or not path.is_relative_to(base)
            or not path.is_file() or path.suffix.lower() not in {".png", ".jpg", ".jpeg", ".log"}):
        raise ValueError("expected a device log or photo in evidence/")
    return path


def decode(path, run, manifest):
    crop = run["crop"]
    if path.suffix.lower() == ".log":
        if crop is not None:
            raise ValueError("a debug log has no grid crop")
        raw = path.read_bytes()
        outcome = results.read_text(raw, manifest)
        if manifest.get("device"):
            lines = [m[0] for m in LINE.finditer(raw.decode("ascii", "ignore"))]
            if lines != run["lines"]:
                raise ValueError("measurements do not match device log")
    else:
        from PIL import Image
        with Image.open(path) as photo:
            if crop is not None:
                if (not isinstance(crop, list) or len(crop) != 4 or any(type(i) is not int for i in crop)
                        or not (0 <= crop[0] < crop[2] <= photo.width and 0 <= crop[1] < crop[3] <= photo.height)):
                    raise ValueError("invalid grid crop")
                photo = photo.crop(tuple(crop))
            outcome = results.read_screen(photo, manifest)
    if outcome is None:
        raise ValueError(f"{path.name}: missing or corrupt guest record")
    return outcome


def inspect(root, platform, build):
    report = read(root / "capture.json")
    phase = report["phase"]
    if (type(phase) is not int or phase not in (*PHASES, 9) or type(report["version"]) is not int
            or report["physical_device"] is not True):
        raise ValueError("expected an explicit physical device capture")
    for field in ("model", "loader", "sdk"):
        value = report[field]
        if not isinstance(value, str) or not value.strip() or not value.isprintable():
            raise ValueError(f"missing hardware {field}")
    if datetime.fromisoformat(report["captured_at"]).tzinfo is None:
        raise ValueError("include the device capture UTC offset")
    rate = report["ticks_per_second"]
    if type(rate) is not int or rate < 1:
        raise ValueError("missing timer frequency")
    plan = identify(root, platform, phase, build)
    if (plan != read(root / "plan.json") or any(plan[k] != report[k] for k in
            ("version", "build", "platform", "phase")) or set(report["runs"]) != set(template(plan)["runs"])):
        raise ValueError("stale, incomplete or foreign hardware image set")
    summary = {k: report[k] for k in ("phase", "model", "loader", "sdk", "captured_at", "ticks_per_second")}
    summary.update(runs={}, passed=0, total=0)
    for suite, key, manifest, _ in selected(root, platform, phase):
        label = suite + "/" + key
        run = report["runs"][label]
        if run["sha256"] != manifest["sha256"]:
            raise ValueError(f"{label}: stale hardware capture")
        path = attachment(root, run["evidence"])
        verdict = decode(path, run, manifest)
        summary["passed"] += sum(verdict["cases"].values())
        summary["total"] += len(verdict["cases"])
        summary["runs"][label] = dict(verdict, sha256=manifest["sha256"], evidence=digest(path))
        if suite == "interop":
            stats = readings(run["lines"], manifest["id"], platform)
            summary["metrics"] = stats
            summary["longest_gc_ticks"] = max(stats["probe"], stats["finish"])
    return summary


def observed(root, platform):
    """Report an emulator only when a raw guest record can be decoded."""
    for summary in sorted((root / ("emulator-" + platform)).glob("*/reports/summary.json")):
        try:
            runs = read(summary)["runs"]
            for key, run in runs.items():
                if key.split("/")[-1] != platform or "record" not in run:
                    continue
                names = list(run["cases"])
                prefix = results.probes(platform)
                if names[:len(prefix)] != prefix:
                    continue
                manifest = {"cases": names, "id": run["id"]}
                actual = results.validate(bytes.fromhex(run["record"]), manifest)
                if actual and actual["cases"] == run["cases"]:
                    return True
        except (OSError, KeyError, ValueError, AttributeError, TypeError):
            # The emulator stages own diagnostics for broken reports.
            continue
    return False


def compare_runs(base, row):
    """A second workflow for the same commit has different guest IDs."""
    for label, device in row["runs"].items():
        suite, key = label.split("/", 1)
        preflight = read(base / suite / "reports" / "summary.json")["runs"][key]
        # Never use the emulator's pass bits as physical observations.
        if (preflight["sha256"] != device["sha256"]
                or preflight["id"] != device["record"][4:12]
                or list(preflight["cases"]) != list(device["cases"])):
            raise ValueError(f"{label}: different image in emulator results")


def collect(root, build, phase=9):
    entries = {}
    verified = set()
    for platform in CATALOG:
        folder = root / ("device-" + platform)
        if not (folder / "capture.json").exists():
            state = "Emulator only" if observed(root, platform) else "No device result"
            entries[platform] = dict(status=state)
            continue
        try:
            row = inspect(folder, platform, build)
            emulator = root / ("emulator-" + platform)
            if emulator.is_dir():
                compare_runs(emulator, row)
            if row["passed"] != row["total"]:
                row["status"] = "Failed"
            elif row["phase"] < phase:
                row["status"] = f"Through phase {row['phase']}"
            else:
                verified.add(platform)
                row["status"] = "Passed"
        except (OSError, KeyError, TypeError, ValueError, IndexError, AttributeError) as e:
            row = dict(status="Invalid", error=str(e))
        entries[platform] = row
    enough = verified == CATALOG.keys() if phase == 9 else all(family & verified for family in FAMILIES)
    errors = any(row["status"] in {"Failed", "Invalid"} for row in entries.values())
    return dict(build=build, phase=phase, platforms=entries, complete=enough and not errors, errors=errors)


def render(report):
    rows = ["## Physical consoles", "",
            "| Platform | Evidence | Cases | Peak requests (B) | Stack touched (B) | Longest stage | Longest GC |",
            "|---|---|---:|---:|---:|---:|---:|"]
    for platform, row in report["platforms"].items():
        lead = f"| {platform.upper()} | {row['status']} |"
        if "metrics" not in row:
            rows.append(lead + " — | — | — | — | — |")
            continue
        stats = row["metrics"]
        def micros(ticks):
            return f"{1e6 * ticks / row['ticks_per_second']:.3f}" if ticks else "<1 tick"
        rows.append(lead + f" {row['passed']}/{row['total']} | {stats['peak_requested']:,} | "
                    f"{stats['stack_touched']:,} | {micros(stats['stage'])} | {micros(row['longest_gc_ticks'])} |")
    rows.extend(["", "Times are in microseconds on the reported device. The interop image measures "
                 "the GC workloads and ABI probes. Stack use is the watermark on the separate test stack.", ""])
    return "\n".join(rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--build", required=True)
    parser.add_argument("--phase", choices=(*PHASES, 9), type=int, default=9)
    parser.add_argument("--pack", choices=CATALOG, help="copy verified images for this platform")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--require", action="store_true", help="fail without physical evidence for the requested phase")
    args = parser.parse_args()
    if args.pack:
        if args.require:
            parser.error("--require is for reports only")
        plan = pack(args.root, args.out, args.pack, args.phase, args.build)
        print(f"Prepared {len(plan['images'])} images for {args.pack}. No physical result recorded.")
    else:
        report = collect(args.root, args.build, args.phase)
        write(args.out, report)
        print(render(report))
        if report["errors"] or args.require and not report["complete"]:
            raise SystemExit("Hardware evidence invalid or incomplete")


if __name__ == "__main__":
    main()
