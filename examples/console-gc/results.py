"""Portable guest test results, shared by every language and console.

The same 18 bytes appear in guest memory, a debug line and a 14x14 grid.
Two check bytes detect read errors. They aren't a trust boundary. Run only
test programs and emulators you trust.
"""
import hashlib
import json
import re
import secrets


def probes(platform):
    names = ["gc/native-lifetimes", "gc/scene-reload", "gc/96-actors"]
    if platform in ("gba", "md"):
        names.append("gc/32-actors" if platform == "gba" else "gc/4-actors")
    return names


def gc_batch():
    return {"suite_id": "gc-only", "checks": 0, "scenes": 0, "shard": 1, "shards": 1, "unsupported": {}}


def expected(cases):
    """Pinned identity and case names shared by all target-specific builds."""
    if not cases:
        return gc_batch(), []
    meta = json.loads((cases / "batch.json").read_text(encoding="utf-8"))
    digest = meta.pop("suite_id")
    if digest != hashlib.sha256(json.dumps(meta, sort_keys=True).encode()).hexdigest():
        raise ValueError("corrupt batch metadata")
    meta["suite_id"] = digest
    return {key: meta[key] for key in gc_batch()}, meta["cases"]


def check_plan(plan):
    """Only publish or replay a complete sequence of distinct image batches."""
    if not isinstance(plan, list) or not plan:
        raise ValueError("incomplete console build")
    names = set()
    for i, (batch, extras) in enumerate(plan, start=1):
        if (not isinstance(batch, dict) or set(batch) != set(gc_batch())
                or batch["shard"] != i or batch["shards"] != len(plan)
                or not isinstance(extras, list) or not extras
                or len(extras) != len(set(extras)) or names.intersection(extras)):
            raise ValueError(f"batch {i}: incomplete, duplicate or out of order")
        names.update(extras)
    return [(batch, extras) for batch, extras in plan]


def prepare(out, platform, cases, negative):
    names = probes(platform)
    objects = []
    batch, extras = expected(cases)
    if cases:
        folder = cases.resolve() / platform
        suite = json.loads((folder / "cases.json").read_text(encoding="utf-8"))
        if (suite["platform"] != platform or not extras or suite["cases"] != extras or
                batch != {key: suite[key] for key in batch}):
            raise ValueError(f"{platform}: missing cases, stale batch or wrong architecture")
        if set(suite["objects"]) not in ({"cases.o", "driver.o"}, {"game.o", "driver.o"}):
            raise ValueError("expected driver.o and a native cases.o or game.o")
        for filename, digest in suite["objects"].items():
            obj = folder / filename
            if hashlib.sha256(obj.read_bytes()).hexdigest() != digest:
                raise ValueError(f"stale case object {obj}")
            objects.append(obj)
        names.extend(extras)
    if len(set(names)) != len(names) or len(names) > 64:
        raise ValueError("expected at most 64 distinct cases per image")
    run_id = secrets.token_hex(4)
    (out / "test_config.h").write_text(
        f"#define LUMEN_TEST_ID 0x{run_id}u\n"
        f"#define LUMEN_EXTRA_CASES {int(bool(objects))}\n"
        f"#define LUMEN_TEST_FAULT {int(negative)}\n", encoding="ascii")
    return {"version": 1, "id": run_id, "platform": platform, "cases": names, "batch": batch}, objects


def save(image, manifest):
    manifest.update(image=image.name, sha256=hashlib.sha256(image.read_bytes()).hexdigest())
    if manifest["platform"] == "ds":
        text = image.with_name("lumen.map").read_text(encoding="utf-8", errors="replace")
        location = re.search(r"\.bss\.lumen_test_output\s+(0x[\da-fA-F]+)", text)
        if location:
            manifest["mailbox"] = int(location[1], 16)
    image.with_name("manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


def load(folder, platform):
    manifest = json.loads((folder / "manifest.json").read_text(encoding="utf-8"))
    image = folder / manifest["image"]
    names = manifest["cases"]
    batch = manifest["batch"]
    prefix = probes(platform)
    if (not isinstance(names, list) or not all(isinstance(n, str) and n.isprintable() and n for n in names)
            or len(set(names)) != len(names) or names[:len(prefix)] != prefix):
        raise ValueError(f"{platform}: invalid or duplicate case names")
    if (not isinstance(batch, dict) or set(batch) != set(gc_batch()) or
            not isinstance(batch["unsupported"], dict) or
            any(not k.isprintable() or type(v) is not int or v < 1 for k, v in batch["unsupported"].items()) or
            any(type(batch[k]) is not int or batch[k] < 0 for k in ("checks", "scenes", "shard", "shards")) or
            not 1 <= batch["shard"] <= batch["shards"] or
            (len(names) == len(prefix) and batch != gc_batch()) or
            (len(names) > len(prefix) and not re.fullmatch("[0-9a-f]{64}", batch["suite_id"]))):
        raise ValueError(f"{platform}: invalid suite metadata")
    if (manifest["version"] != 1 or manifest["platform"] != platform or
            not re.fullmatch("[0-9a-f]{8}", manifest["id"]) or
            not 1 <= len(manifest["cases"]) <= 64 or
            image.parent != folder or hashlib.sha256(image.read_bytes()).hexdigest() != manifest["sha256"]):
        raise ValueError(f"{platform}: wrong image, manifest or digest")
    return manifest, image


def validate(data, manifest):
    """Return a result only when the exact expected guest has finished."""
    if len(data) != 18 or data[:2] != b"\xa7\x01" or data[2:6].hex() != manifest["id"]:
        return None
    if data[6] != len(manifest["cases"]) or not 1 <= data[6] <= 64:
        return None
    if data[16] != sum(data[:16]) % 256 or data[17] != sum((i + 1) * b for i, b in enumerate(data[:16])) % 256:
        return None
    passed = int.from_bytes(data[8:16], "little")
    if passed >> data[6] or (passed == (1 << data[6]) - 1) != (data[7] == 0):
        return None
    return {"record": data.hex(), "first_error": data[7],
            "cases": {name: bool(passed & (1 << i)) for i, name in enumerate(manifest["cases"])}}


def read_text(raw, manifest):
    """Search an SDK log or a libretro save state, ignoring unrelated output."""
    for match in re.finditer(rb"LUMEN1:([0-9A-Fa-f]{36})(?![0-9A-Fa-f])", raw):
        result = validate(bytes.fromhex(match[1].decode("ascii")), manifest)
        if result is not None:
            return result
    return None


def read_screen(image, manifest):
    """Decode only a fully framed binary grid. No template or OCR needed."""
    from PIL import Image

    # Renderers can letterbox and scale each axis independently. Use the
    # bright glyphs of the outer border to locate the grid and its pitch.
    gray = image.convert("L")
    for threshold in (150, 88, 205):
        ink = gray.point([0] * threshold + [255] * (256 - threshold))
        box = ink.getbbox()
        if not box:
            continue
        x, y, right, bottom = box
        if right - x < 42 or bottom - y < 28:
            continue
        # The X glyph covers about half a horizontal cell and most of
        # a vertical cell. Try a few margins for different bitmap fonts.
        for mx, my in ((0.25, 0.1), (0.32, 0.22), (0.16, 0.0)):
            dx, dy = round((right - x) * mx / 13), round((bottom - y) * my / 13)
            crop = ink.crop((x - dx, y - dy, right + dx, bottom + dy))
            grid = crop.resize((14, 14), Image.Resampling.BOX)
            border = [grid.getpixel((i, j)) for i in range(14) for j in range(14)
                      if i in (0, 13) or j in (0, 13)]
            level = sum(border) / len(border)
            if level < 6 or min(border) < level * 0.32:
                continue
            data = bytearray(18)
            for bit in range(144):
                value = grid.getpixel((1 + bit % 12, 1 + bit // 12))
                if value > level * 0.5:
                    data[bit // 8] |= 1 << (bit % 8)
            result = validate(data, manifest)
            if result is not None:
                return result
    return None
