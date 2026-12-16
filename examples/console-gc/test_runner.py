"""Host-only tests. No SDK, console or emulator installation required."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
import xml.etree.ElementTree as ET

from PIL import Image, ImageDraw

import cases
import ci
import emulators
import library
import negative_control
import results
import setup_linux

HERE = Path(__file__).resolve().parent


def record(count=3, passed=7, code=0, identity="12345678"):
    data = b"\xa7\x01" + bytes.fromhex(identity) + bytes((count, code)) + passed.to_bytes(8, "little")
    return data + bytes((sum(data) & 255, sum((i + 1) * b for i, b in enumerate(data)) & 255))


def grid(data):
    image = Image.new("RGB", (380, 240))
    draw = ImageDraw.Draw(image)
    for y in range(14):
        for x in range(14):
            bit = (y - 1) * 12 + x - 1
            if (x in (0, 13) or y in (0, 13) or data[bit // 8] >> (bit % 8) & 1):
                a, b = 53 + x * 16, 20 + y * 12
                draw.line((a, b, a + 7, b + 9), fill="white", width=2)
                draw.line((a + 7, b, a, b + 9), fill="white", width=2)
    return image


class LinuxSetupTest(unittest.TestCase):
    def test_pins_checked_on_cache_hits_and_before_installing(self):
        blob = b"small archive"
        sha = hashlib.sha256(blob).hexdigest()
        with tempfile.TemporaryDirectory() as work, mock.patch.object(setup_linux, "run") as run:
            cache = Path(work)
            path = cache / sha
            run.side_effect = lambda *cmd: Path(cmd[-2]).write_bytes(blob)
            self.assertEqual(setup_linux.fetch(cache, "https://example.invalid", sha), path)
            self.assertEqual(setup_linux.fetch(cache, "https://example.invalid", sha), path)
            run.assert_called_once()
            path.write_bytes(b"damaged")
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                setup_linux.fetch(cache, "https://example.invalid", sha)
            wrong = "1" * 64
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                setup_linux.fetch(cache, "https://example.invalid", wrong)
            self.assertFalse((cache / wrong).exists())

    def test_install_keeps_existing_directory(self):
        with tempfile.TemporaryDirectory() as work, mock.patch.object(setup_linux, "run") as run:
            root = Path(work)
            with self.assertRaises(FileExistsError):
                setup_linux.install(root, root / "cache", {"gc"})
            run.assert_not_called()


class ProtocolTest(unittest.TestCase):
    def setUp(self):
        self.manifest = {"id": "12345678", "cases": ["one", "two", "three"]}

    def test_exact_case_bitmap(self):
        data = record(passed=5, code=17)
        result = results.validate(data, self.manifest)
        self.assertEqual(result["first_error"], 17)
        self.assertEqual(result["cases"], {"one": True, "two": False, "three": True})
        self.manifest["cases"] = list(map(str, range(64)))
        mask = (1 << 64) - 1
        self.assertTrue(all(results.validate(record(64, mask), self.manifest)["cases"].values()))
        self.assertFalse(results.validate(record(64, mask >> 1, 23), self.manifest)["cases"]["63"])

    def test_other_image_corruption_and_inconsistent_flags(self):
        for data in (record(identity="12345679"), record(2, 3), record(3, 5), record(3, 7, 9),
                     record(3, 15, 2), record()[:-1], record(0, 0), b"\0" * 18):
            self.assertIsNone(results.validate(data, self.manifest))
        for i in range(18):
            damaged = bytearray(record())
            damaged[i] ^= 0x01
            self.assertIsNone(results.validate(damaged, self.manifest))

    def test_debug_text_in_noise(self):
        raw = b"\0boot\nLUMEN1:" + record(identity="00000000").hex().encode() + b"\n"
        self.assertIsNone(results.read_text(raw, self.manifest))
        raw += b"logger: LUMEN1:" + record().hex().upper().encode()
        self.assertIsNone(results.read_text(raw + b"0", self.manifest))
        self.assertEqual(results.read_text(raw + b"\r\n", self.manifest)["record"], record().hex())

    def test_libretro_ram_both_word_orders(self):
        manifest = {**self.manifest, "platform": "md"}
        for start in [0, 1]:
            raw = (bytes(start) + b"LUMEN1:" + record().hex().encode() + b"\n").ljust(64, b"\0")
            swapped = bytearray(64)
            swapped[1::2], swapped[::2] = raw[::2], raw[1::2]
            for data in [raw, bytes(swapped)]:
                self.assertEqual(emulators.read_ram(data, manifest), results.validate(record(), manifest))
            self.assertIsNone(emulators.read_ram(swapped, {**manifest, "platform": "psx"}))
            self.assertIsNone(emulators.read_ram(swapped, {**manifest, "id": "12345679"}))

    def test_scaled_letterboxed_grid(self):
        for data in [record(), record(passed=2, code=254)]:
            for size in [(380, 240), (640, 480), (820, 356)]:
                image = grid(data).resize(size)
                self.assertEqual(results.read_screen(image, self.manifest), results.validate(data, self.manifest))
        for image in (grid(record(identity="00000000")), grid(bytes(18)),
                      Image.new("RGB", (640, 480)), Image.new("RGB", (640, 480), "#00ff00")):
            self.assertIsNone(results.read_screen(image, self.manifest))

    def test_hosted_totals_are_separate_and_complete(self):
        exported = {"cases": ["numeric"], "skipped": ["module", "async"]}
        summary = {"targets": ci.TEST262_DIRS, "total": {"pass": 2, "fail": 0, "skip": 1}}
        ci.verify_hosted(summary, exported)
        for override in [{"pass": 1}, {"fail": 1, "skip": 0}, {"pass": 0, "skip": 3},
                         {"pass": 4, "skip": -1}]:
            bad = {**summary, "total": {**summary["total"], **override}}
            with self.assertRaises(ValueError):
                ci.verify_hosted(bad, exported)
        with self.assertRaises(ValueError):
            ci.verify_hosted({**summary, "targets": ["language"]}, exported)

    def test_wiiu_fp_helpers_preserve_the_external_abi(self):
        from llvmlite import binding as llvm
        ir = llvm.parse_assembly("""
            define double @move(ptr %body, double %speed) {
              %x = load double, ptr %body
              %a = fadd double %x, %speed
              %b = fsub double %x, 0x0000000000000001
              %c = fdiv double %b, %a
              ret double %c
            }
            define float @scale(float %x, float %y) {
              %a = fmul float %x, %y
              ret float %a
            }
        """)
        result = cases.wiiu_arithmetic(ir)
        result.verify()
        for name in ("move", "scale"):
            self.assertEqual(str(ir.get_function(name).global_value_type),
                             str(result.get_function(name).global_value_type))
        self.assertIn("fadd double", str(ir))
        for name in ("__adddf3", "__subdf3", "__divdf3", "__mulsf3"):
            self.assertEqual(str(result).count(f"@{name}("), 2)
        block = next(iter(result.get_function("move").blocks))
        sub = next(inst for inst in block.instructions if inst.name == "b")
        self.assertEqual(list(sub.operands)[1].get_constant_value(), 5e-324)
        with self.assertRaises(ValueError):
            cases.wiiu_arithmetic(llvm.parse_assembly(str(ir).replace("fadd double", "fadd fast double")))

    def test_native_driver(self):
        self.assertIn("0x8000000000000000", cases.word("F64", -0.0))
        self.assertIn("0xffffffff", cases.word("I32", -1))
        self.assertIn("0x7fc00000", cases.word("F32", "0x7fc00000"))
        with self.assertRaises(ValueError):
            cases.word("I32", 1 << 31)
        with self.assertRaises(ValueError):
            cases.word("F32", "0x100000000")
        fn = {"step": (None, "step", ["F64", "F64"], "F64")}
        with self.assertRaises(ValueError):
            cases.driver(fn, [{"name": "arity", "checks": [["step", [2], 3]]}])
        with self.assertRaises(ValueError):
            cases.driver({"step": (None, "step", ["I32"], "I32")}, [{"name": "wrong", "scene": "step"}])
        self.assertIn("lumen_run_scene(step)", cases.driver(fn, [{"name": "wrap", "scene": "step"}]))

    def test_record_pointers_are_owned_by_the_guest(self):
        fn = {"step": (None, "step", ["F64*"], "F64")}
        src = cases.driver(fn, [{"name": "fields", "record": "step"}])
        self.assertIn("extern double step(double *);", src)
        self.assertIn("lumen_run_record(step)", src)
        for bad in ({"checks": [["step", [0], 1]]}, {"record": "step", "checks": []},
                    {"scene": "step", "record": "step"}):
            with self.assertRaises(ValueError):
                cases.driver(fn, [{"name": "invalid", **bad}])


class GameTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.manifest = self.root / "game.json"
        self.spec = {"functions": {"update": ["game.js", "move", ["F64*", "F64"], "F64"],
                                   "score": ["Game.dll", "Body::Score", [], "I32"]},
                     "explicit_params": ["update"], "record_fields": ["speed", "x"]}
        self.manifest.write_text(json.dumps(self.spec), encoding="utf-8")

    def test_shared_field_order_and_signatures(self):
        functions, fields, explicit = library.describe(self.spec, self.root)
        self.assertEqual(explicit, {"lumen_game_update"})
        self.assertEqual(functions["lumen_game_update"][0], (self.root / "game.js").resolve())
        header = library.header(functions, fields)
        self.assertIn("double lumen_game_update(double *, double);", header)
        self.assertIn("int lumen_game_score(void);", header)
        self.assertIn("lumen_field_speed = 0,", header)
        self.assertIn("lumen_field_x = 1,", header)
        self.assertIn("LUMEN_FIELD_COUNT = 2", header)
        game, fields, _ = library.describe(cases.read_manifest(HERE / "game/game.json"), HERE)
        self.assertEqual(len(game), 16)
        self.assertIn("double lumen_game_collide_js(double *, double *, double);",
                      library.header(game, fields))

    def test_multiple_records(self):
        pair = ["a.py", "step", ["F64*", "F64*"], "F64"]
        spec = {"functions": {"step": pair}, "record_fields": ["x"]}
        functions, fields, _ = library.describe(spec, self.root)
        self.assertIn("double lumen_game_step(double *, double *);", library.header(functions, fields))
        with self.assertRaisesRegex(ValueError, "no numeric inputs"):
            library.describe({**spec, "explicit_params": ["step"]}, self.root)

    def test_invalid_export_contracts(self):
        for fields in [[], ["x", "x"], ["x;y"], ["x", 1], ["v" + str(i) for i in range(65)]]:
            with self.assertRaises(ValueError):
                library.describe({**self.spec, "record_fields": fields}, self.root)
        for override in [{"functions": {}}, {"explicit_params": "update"}, {"explicit_params": ["missing"]},
                         {"explicit_params": ["score"]}, {"explicit_params": ["update", "update"]}]:
            with self.assertRaises(ValueError):
                library.describe({**self.spec, **override}, self.root)
        for name, params, result in [("bad-key", [], "I32"), ("step", ["F64", "F64*"], "F64"),
                                     ("step", ["F64*", "F64", "F64*"], "F64"), ("step", [], "F64*"),
                                     ("step", ["F64*"] * 256, "I32"), ("step", [[]], "I32"),
                                     ("step", ["string"], "I32")]:
            with self.assertRaises(ValueError):
                library.describe({"record_fields": ["x"],
                                  "functions": {name: ["a.py", "step", params, result]}}, self.root)
        self.manifest.write_text('{"functions":{"a":[],"a":[]}}')
        with self.assertRaisesRegex(ValueError, "duplicate"):
            cases.read_manifest(self.manifest)

    @mock.patch("cases.compile_functions", return_value="; IR")
    def test_reprepare_invalidates_old_test_and_edited_inputs(self, compile_fn):
        client = self.root / "check.c"
        client.write_text("unsigned lumen_check_game(void) { return 0; }")
        out = self.root / "exports"
        library.prepare(out, None, self.manifest, client)
        self.assertEqual(results.expected(out)[1], ["game/integration"])
        (out / "game.h").write_text("changed")
        with self.assertRaisesRegex(ValueError, "inputs changed"):
            library.emit(out, "ds")
        library.prepare(out, None, self.manifest, None)
        self.assertFalse((out / "batch.json").exists())
        self.assertEqual(set(cases.read_manifest(out / "library.json")["inputs"]), {"game.h", "game.ll"})
        self.manifest.write_text("{}")
        with self.assertRaises(ValueError):
            library.prepare(out, None, self.manifest, None)
        self.assertFalse((out / "library.json").exists())
        self.assertEqual(compile_fn.call_count, 2)


class EndToEndTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.out = self.root / "reports"
        self.manifest = self.image("ds")
        self.config = self.root / "config.json"
        self.log(record())

    def image(self, platform):
        folder = self.root / "tests" / platform
        folder.mkdir(parents=True)
        meta, _ = results.prepare(folder, platform, None, False)
        meta["id"] = "12345678"
        image = folder / "test.bin"
        image.write_bytes(b"fixture")
        (folder / "lumen.map").write_text(".bss.lumen_test_output 0x02012340\n")
        results.save(image, meta)
        return folder / "manifest.json"

    def log(self, data=None, command=None):
        if command is None:
            code = f"print('LUMEN1:{data.hex()}', flush=True)"
            command = [sys.executable, "-B", "-c", code, "{image}"]
        driver = {"kind": "log", "command": command}
        self.config.write_text(json.dumps({"ds": driver, "gc": driver}), encoding="utf-8")

    def invoke(self, *args, targets=("ds",), status=1):
        p = subprocess.run([sys.executable, "-B", HERE / "run_tests.py", "--target-dir", self.root,
                            "--config", self.config, "--only", *targets, "--timeout", "2", *args],
                           capture_output=True, timeout=25, text=True)
        self.assertEqual(p.returncode, status, p.stdout + p.stderr)
        summary = json.loads((self.out / "summary.json").read_text(encoding="utf-8"))
        xml = ET.parse(self.out / "junit.xml").getroot()
        self.assertEqual(int(xml.get("errors")), summary["total"]["errors"])
        self.assertEqual(int(xml.get("failures")), summary["total"]["failed"])
        self.assertEqual(len(xml.findall(".//testcase")), int(xml.get("tests")))
        return summary

    def test_negative_control_requires_exact_guest_failure_on_each_machine(self):
        platforms = ["ds", "gba"]
        runs = {p: {"cases": {name: bool(i) for i, name in enumerate(results.probes(p))},
                    "first_error": 254} for p in platforms}
        report = {"runs": runs, "total": {"failed": 2, "errors": 0}}
        negative_control.verify(platforms, 1, report)
        for incomplete in [[], ["ds"]]:
            with self.assertRaises(ValueError):
                negative_control.verify(incomplete, 1, report)
        for status in [0, 2]:
            with self.assertRaises(ValueError):
                negative_control.verify(platforms, status, report)
        runs["gba"]["first_error"] = 4
        with self.assertRaises(ValueError):
            negative_control.verify(platforms, 1, report)
        runs["gba"]["first_error"] = 254
        runs["gba"]["cases"]["gc/32-actors"] = False
        with self.assertRaises(ValueError):
            negative_control.verify(platforms, 1, report)

    def test_guest_pass_fail_and_stale_logs(self):
        result = self.invoke(status=0)
        self.assertEqual(result["total"]["passed"], 3)
        self.assertEqual(result["runs"]["ds"]["channel"], "debug log")
        self.log(record(passed=6, code=254))
        result = self.invoke()
        self.assertEqual(result["total"]["failed"], 1)
        self.assertFalse(result["runs"]["ds"]["cases"]["gc/native-lifetimes"])
        for bad in [record(identity="ffffffff"), record()[:-1], bytes(18)]:
            self.log(bad)
            self.assertEqual(self.invoke()["total"]["errors"], 1)

    def test_guest_output_in_private_log(self):
        self.image("wiiu")
        code = ("from pathlib import Path; path = Path.home() / '.local/share/Cemu/log.txt'; "
                "path.parent.mkdir(parents=True); "
                f"path.write_bytes(b'.' * 70000 + b'[OSConsole] LUMEN1:{record().hex()}\\n')")
        driver = {"kind": "log", "logging": "cemu",
                  "command": [sys.executable, "-B", "-c", code, "{image}"]}
        self.config.write_text(json.dumps({"wiiu": driver}), encoding="utf-8")
        run = self.invoke(targets=("wiiu",), status=0)["runs"]["wiiu"]
        self.assertEqual(run["channel"], "debug log")
        self.assertEqual((self.out / run["directory"] / "guest.log").stat().st_size, 65536)

    def test_profiles_are_temporary_and_logging_is_isolated(self):
        for preset, suffix, setting in [
                ("azahar", "azahar-emu/qt-config.ini", "Debug.Emulated:Debug"),
                ("cemu", "Cemu/settings.xml", "<logflag>131072</logflag>"),
                ("ppsspp", "ppsspp/PSP/SYSTEM/ppsspp.ini", "PrintfLevel = 4")]:
            emulators.enable_logging(self.root, preset)
            path = self.root / ".config" / suffix
            self.assertIn(setting, path.read_text(encoding="utf-8"))
            with self.assertRaises(FileExistsError):
                emulators.enable_logging(self.root, preset)
        run = self.invoke(status=0)["runs"]["ds"]
        self.assertFalse((self.out / run["directory"] / "home").exists())
        self.assertFalse((self.out / run["directory"] / "job.json").exists())
        driver = {"kind": "log", "command": ["unused"], "env": {"HOME": str(self.root)}}
        self.config.write_text(json.dumps({"ds": driver}), encoding="utf-8")
        self.assertIn("isolated", self.invoke()["runs"]["ds"]["error"])

    def test_broken_or_missing_driver(self):
        self.log(command=[str(self.root / "missing-program"), "{image}"])
        self.assertEqual(self.invoke()["total"]["errors"], 1)
        self.log(command=[sys.executable, "-B", "-c", "import time; time.sleep(20)", "{image}"])
        self.assertIn("completion record", self.invoke()["runs"]["ds"]["error"])
        self.config.write_text("{", encoding="utf-8")
        self.assertEqual(self.invoke(status=2)["total"]["errors"], 1)

    def test_wrong_platform_tampered_image_duplicate_names(self):
        meta = json.loads(self.manifest.read_text())
        self.assertEqual(meta["mailbox"], 0x02012340)
        for override in [{"platform": "gc"}, {"sha256": "0" * 64}, {"cases": ["a"] * 3},
                         {"image": "../test.bin"}, {"id": "xyz"}]:
            self.manifest.write_text(json.dumps({**meta, **override}))
            self.assertEqual(self.invoke()["total"]["errors"], 1)
        self.manifest.write_text(json.dumps(meta))
        self.manifest.with_name("test.bin").write_bytes(b"changed")
        self.assertEqual(self.invoke()["total"]["errors"], 1)

    def test_mixed_images_and_skip_policy(self):
        other = self.image("gc")
        meta = json.loads(other.read_text())
        meta["batch"].update(suite_id="a" * 64, checks=1, unsupported={"dynamic call": 7})
        meta["cases"].append("script")
        other.write_text(json.dumps(meta))
        result = self.invoke(targets=("ds", "gc"))
        self.assertIn("different test cases", result["runs"]["gc"]["error"])
        self.log(record(4, 15))
        self.assertEqual(self.invoke(targets=("gc",), status=0)["total"]["skipped_groups"], 1)
        self.assertEqual(self.invoke("--fail-on-skip", targets=("gc",))["total"]["passed"], 4)

    def test_replay_preserves_all_batches_and_detects_incomplete_builds(self):
        plan = []
        index = self.root / "tests/index.json"
        for i in [1, 2]:
            folder = self.root / f"tests/batch-{i}/ds"
            folder.mkdir(parents=True)
            meta = json.loads(self.manifest.read_text())
            meta["batch"].update(suite_id=str(i) * 64, checks=1, shard=i, shards=2)
            extras = [f"script-{i}"]
            plan.append([meta["batch"], extras])
            meta["cases"].extend(extras)
            (folder / "test.bin").write_bytes(b"fixture")
            (folder / "manifest.json").write_text(json.dumps(meta))
        self.log(record(4, 15))
        index.write_text(json.dumps(plan))
        result = self.invoke(status=0)
        self.assertEqual(result["total"]["passed"], 8)
        self.assertTrue(result["runs"]["batch-1/ds"]["cases"]["script-1"])
        self.assertTrue(result["runs"]["batch-2/ds"]["cases"]["script-2"])
        for bad in ([], plan[:1], plan[::-1], plan + plan):
            index.write_text(json.dumps(bad))
            self.assertEqual(self.invoke(status=2)["total"]["errors"], 1)
        plan[1][1] = plan[0][1]
        index.write_text(json.dumps(plan))
        self.assertEqual(self.invoke(status=2)["total"]["errors"], 1)

    def test_failed_rebuild_invalidates_previous_image(self):
        p = subprocess.run([sys.executable, "-B", HERE / "sdk.py", "--target-dir", self.root,
                            "--tests", "--cases", self.root / "missing", "ds"],
                           capture_output=True, timeout=10)
        self.assertNotEqual(p.returncode, 0)
        self.assertFalse(self.manifest.exists())
        self.assertEqual(self.invoke()["total"]["errors"], 1)

    def test_batch_and_object_integrity(self):
        cases_dir = self.root / "cases"
        folder = cases_dir / "ds"
        folder.mkdir(parents=True)
        meta = {**results.gc_batch(), "cases": ["script"], "checks": 1}
        del meta["suite_id"]
        meta["suite_id"] = hashlib.sha256(json.dumps(meta, sort_keys=True).encode()).hexdigest()
        (cases_dir / "batch.json").write_text(json.dumps(meta))
        objects = {}
        for name in ("cases.o", "driver.o"):
            (folder / name).write_bytes(b"object")
            objects[name] = hashlib.sha256(b"object").hexdigest()
        (folder / "cases.json").write_text(json.dumps(dict(meta, platform="ds", objects=objects)))
        self.assertEqual(len(results.prepare(self.root, "ds", cases_dir, False)[1]), 2)
        (folder / "cases.o").write_bytes(b"other")
        with self.assertRaisesRegex(ValueError, "stale case object"):
            results.prepare(self.root, "ds", cases_dir, False)
        self.assertEqual(self.invoke("--cases", cases_dir)["total"]["errors"], 1)


if __name__ == "__main__":
    unittest.main()
