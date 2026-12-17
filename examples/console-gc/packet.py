"""Compare a direct numeric import with the parser-free VM on the same SDK."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess

import baseline
import cases
import ci
import negative_control

HERE = Path(__file__).resolve().parent / "packet"
CONTROLS = ["packet/native"]
CHECKS = ["packet/required-service", "packet/staging-cap", "packet/truncated",
          "packet/owned-module", "packet/second-entry", "packet/native-bytecode"]
REPLACEMENTS = ["reload/damaged", "reload/frame-shape", "reload/native-borrow", "reload/fresh-call",
                "reload/overlap", "reload/pinned-closure", "reload/pinned-generator", "reload/state-recovery"]
PROFILE = ("ds", "gc")


def source(name, data):
    return "static const unsigned char " + name + "[] = {\n" + "\n".join(
        "    " + ", ".join(f"0x{v:02x}" for v in data[i:i+16]) + "," for i in range(0, len(data), 16)
    ) + "\n};\n"


def replacement_inputs(out, producer):
    folder = out / "versions"
    subprocess.run([producer, folder, "--versions"], timeout=30, check=True)
    inputs = [(folder / f"version-{i}.lpk").read_bytes() for i in range(1, 9)]
    inputs.append((folder / "incompatible.lpk").read_bytes())
    if not 0 < len(inputs[0]) <= 640 or any(len(b) != len(inputs[0]) for b in inputs):
        raise ValueError("expected nine bounded, equal-length test versions")
    names = [f"version_{i}" for i in range(1, len(inputs) + 1)]
    return ("#define LUMEN_PACKED\n#define LUMEN_RELOAD\n"
            + "".join(source(name, data) for name, data in zip(names, inputs, strict=True))
            + "static const unsigned char *const versions[] = {" + ", ".join(names) + "};\n")


def prepare(out, app, producer, *, reload=False):
    out.mkdir(parents=True, exist_ok=True)
    spec = dict(source=str(HERE / "native.js"), entry="nativeUpdate", symbol="native_update",
                params=["f64"], closed=True)
    binding = dict(binding="updateSlot", symbol="host_update_slot", params=["f64"], result="f64", nounwind=True)
    info = cases.compile_program(out, app, "size", "cases", [spec], imports=[binding])
    if (info["imports"] != ["host_update_slot"] or len(info["native"]) != 1
            or info["native"][0]["declaration"] != "double host_update_slot(double);"):
        raise ValueError(f"expected a single numeric slot import, got {info}")
    image = out / "kernel.lpk"
    subprocess.run([producer, image], timeout=30, check=True)
    if not 0 < image.stat().st_size <= 512:
        raise ValueError("unbounded test package")
    driver = (HERE / "driver.c").read_text(encoding="utf-8")
    batches = [("direct", CONTROLS, ""),
               ("packed", CHECKS, "#define LUMEN_PACKED\n" + source("kernel", image.read_bytes()))]
    if reload:
        batches.append(("reload", REPLACEMENTS, replacement_inputs(out, producer)))
    for n, (key, names, prefix) in enumerate(batches, 1):
        folder = out / key
        folder.mkdir(exist_ok=True)
        shutil.copyfile(out / "cases.bc", folder / "cases.bc")
        (folder / "driver.c").write_text(prefix + driver, encoding="utf-8")
        (folder / "unsupported.json").write_text("[]\n", encoding="ascii")
        cases.write_manifest(folder, names, ("cases.bc", "driver.c", "unsupported.json"),
                             checks=len(names), shard=n, parts=len(batches))
        yield folder


def measure(out, platform, *, reload=False):
    images = baseline.images(out, platform)
    direct, packed = [images[f"batch-{i}/{platform}"] for i in (1, 2)]
    if not all(all(image["cases"].values()) for image in images.values()):
        raise ValueError("packet or control failed")
    negative_control.check_minimal_image(out / "tests/batch-1" / platform / "lumen.elf")
    if "lumen_packet_probe" not in packed["bodies"]:
        raise ValueError(f"{platform}: missing packet probe")
    delta = {key: packed["sizes"][key] - direct["sizes"][key] for key in ("text", "data", "bss")}
    report = {"images": images, "delta": delta, "package": (out / "exports/kernel.lpk").stat().st_size}
    if reload:
        mixed = images[f"batch-3/{platform}"]
        if "lumen_packet_reload" not in mixed["bodies"] or "lumen_packet_reload" in packed["bodies"]:
            raise ValueError(f"{platform}: reload service leaked or absent")
        report["reload_delta"] = {k: mixed["sizes"][k] - packed["sizes"][k] for k in delta}
        report["versions"] = sum(p.stat().st_size for p in (out / "exports/versions").glob("*.lpk"))
        print(platform, "replaceable minus packed", report["reload_delta"])
    (out / "measurement.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(platform, "mixed minus direct", delta)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--lumen", type=Path, required=True)
    parser.add_argument("--producer", type=Path, required=True)
    parser.add_argument("--archive-dir", type=Path, required=True)
    parser.add_argument("--only", choices=PROFILE, required=True)
    parser.add_argument("--config", type=Path)
    parser.add_argument("--reload", action="store_true", help="also run versioned replacement")
    args = parser.parse_args()
    base = args.out.resolve()
    flags = []
    for folder in prepare(base / "exports", args.lumen.resolve(), args.producer.resolve(), reload=args.reload):
        cases.emit(folder, args.only)
        flags.extend(["--cases", folder])
    if args.config:
        flags.extend(["--config", args.config.resolve()])
    ci.script("ci.py", "--target-dir", base, "--archive-dir", args.archive_dir.resolve(),
              "--only", args.only, "--timeout", "150", *flags)
    measure(base, args.only, reload=args.reload)


if __name__ == "__main__":
    main()
