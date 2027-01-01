"""Host-only tests. No SDK, console or emulator installation required."""
import configparser
import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
import xml.etree.ElementTree as ET

from PIL import Image, ImageDraw

import argparse
import baseline
import ram
import cases
import console_targets
import emulators
import feature_sources
import game
import hardware
import interop
import matrix
import negative_control
import packet
import probes
import profiles
import programs
import results
import services
import setup_linux
import source_trap
import wasm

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


class HardwareTest(unittest.TestCase):
    """Use synthetic images only inside a temporary directory."""

    # Every suite of an image set with its cases.
    CASES = {**hardware.CHECKS, "programs": ["programs/python/a", "probes/lua"], "game": ["game/lua"]}

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def suites(self, platform):
        return {suite: results.probes(platform) + self.CASES[suite] for suite in baseline.suites(platform)}

    def total(self, platform):
        return sum(map(len, self.suites(platform).values()))

    def preflight(self, platform="gc", negative=False, fail=False):
        """Write the images and emulator reports of every suite. Returns the guest record of each."""
        records = {}
        for suite, names in self.suites(platform).items():
            base = self.root / ("emulator-" + platform) / suite
            batch = results.gc_batch()
            if self.CASES[suite]:
                batch.update(suite_id="a" * 64, checks=len(self.CASES[suite]))
            manifest = dict(version=1, id="12345678", platform=platform, cases=names, batch=batch)
            if suite == "interop":
                manifest["device"] = True
                if negative:
                    manifest["negative_control"] = True
            folder = base / "tests" / platform
            folder.mkdir(parents=True)
            for file in ("lumen.elf", "lumen.map", "sdk-compiler.txt"):
                (folder / file).write_text(file, encoding="utf-8")
            image = folder / console_targets.CATALOG[platform]["image"]
            image.write_bytes(b"fixture")
            results.save(image, manifest)
            wrong = int(fail and suite == "interop")
            data = records[suite] = record(len(names), (1 << len(names)) - 1 - wrong, wrong)
            run = dict(results.validate(data, manifest), id=manifest["id"],
                       batch=manifest["batch"], sha256=manifest["sha256"])
            (base / "reports").mkdir()
            hardware.write(base / "reports/summary.json", {"runs": {platform: run}})
        return records

    @staticmethod
    def metrics(platform="gc", **changes):
        sample = dict(stage=1024, peak_requested=console_targets.CATALOG[platform]["slab_bytes"] + 360,
                      stack_touched=1008, probe=10, finish=20, frame=512)
        sample.update(changes)
        words = [0x12345678, *sample.values()]
        check = 0
        for word in words:
            check ^= word
        words.append(check)
        return [f"{a} {words[2*i]:08X} {b} {words[2*i+1]:08X}"
                for i, (a, b) in enumerate(("IT", "MS", "PF", "DC"))]

    def prepared(self, platform="gc"):
        records = self.preflight(platform)
        dest = self.root / ("device-" + platform)
        plan = hardware.pack(self.root / ("emulator-" + platform), dest, platform, "job")
        report = hardware.template(plan)
        report.update(model="test", loader="text", sdk="mock", ticks_per_second=1000000,
                      captured_at="2026-01-01T10:00:00+01:00", physical_device=True)
        (dest / "evidence").mkdir()
        for suite, data in records.items():
            run = report["runs"][f"{suite}/{platform}"]
            run["evidence"] = suite + ".log"
            text = "LUMEN1:" + data.hex()
            if suite == "interop":
                run["lines"] = self.metrics(platform)
                text += "\n" + "\n".join(run["lines"])
            (dest / "evidence" / run["evidence"]).write_text(text, encoding="ascii")
        return dest, report, report["runs"]["interop/" + platform], records["interop"]

    def test_an_image_set_has_every_suite_of_its_console(self):
        self.assertNotIn("game", baseline.suites("gba"))
        self.assertEqual(set(baseline.suites("ds")), set(baseline.SUITES))
        self.preflight("gba")
        root = self.root / "emulator-gba"
        self.assertEqual(len(hardware.identify(root, "gba", "job")["images"]), len(baseline.suites("gba")))
        report = root / "services/tests/gba/manifest.json"
        manifest = json.loads(report.read_text(encoding="utf-8"))
        manifest["cases"].pop()
        report.write_text(json.dumps(manifest), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "incomplete case list"):
            hardware.identify(root, "gba", "job")

    def test_require_physical_evidence_for_every_console(self):
        dest, report, _, _ = self.prepared("ds")
        entry = hardware.collect(self.root, "job")
        self.assertEqual(entry["platforms"]["ds"]["status"], "Emulator only")
        self.assertFalse(entry["complete"])
        self.assertFalse((dest / "capture.json").exists())
        hardware.write(dest / "capture.json", baseline.read(dest / "capture.template.json"))
        self.assertTrue(hardware.collect(self.root, "job")["errors"])
        hardware.write(dest / "capture.json", report)
        for platform in console_targets.CATALOG:
            if platform != "ds":
                self.assertFalse(hardware.collect(self.root, "job")["complete"])
                dest, report, _, _ = self.prepared(platform)
                hardware.write(dest / "capture.json", report)
        complete = hardware.collect(self.root, "job")
        self.assertTrue(complete["complete"], complete)
        self.assertIn("20.000", hardware.render(complete))

    def test_copy_declines_fault_and_failed_preflight(self):
        for platform, negative in (("md", True), ("gc", False)):
            self.preflight(platform, negative, not negative)
            with self.assertRaises(ValueError):
                hardware.pack(self.root / ("emulator-" + platform), self.root / platform, platform, "job")

    def test_capture_tied_to_exact_images_and_build(self):
        dest, report, run, _ = self.prepared()
        hardware.write(dest / "capture.json", report)
        self.assertEqual(hardware.inspect(dest, "gc", "job")["total"], self.total("gc"))
        with self.assertRaises(ValueError):
            hardware.inspect(dest, "gc", "old")
        for changed in (dict(ticks_per_second=True), dict(model=" "), dict(captured_at="2026-01-01"),
                        dict(physical_device=False), dict(runs={}), dict(version=1)):
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                hardware.write(dest / "capture.json", {**report, **changed})
                hardware.inspect(dest, "gc", "job")
        for changed in (dict(sha256="b" * 64), dict(evidence="../plan.json"), dict(lines=self.metrics(probe=8))):
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                runs = {**report["runs"], "interop/gc": {**run, **changed}}
                hardware.write(dest / "capture.json", {**report, "runs": runs})
                hardware.inspect(dest, "gc", "job")
        hardware.write(dest / "capture.json", report)
        (dest / "interop/tests/gc/lumen.map").write_text("stale", encoding="ascii")
        self.assertEqual(hardware.collect(self.root, "job")["platforms"]["gc"]["status"], "Invalid")

    def test_photo_crop_and_failing_guest_record(self):
        dest, report, run, data = self.prepared()
        run.update(evidence="capture.png", crop=[45, 10, 290, 200])
        hardware.write(dest / "capture.json", report)
        path = dest / "evidence" / run["evidence"]
        grid(data).save(path)
        self.assertEqual(hardware.inspect(dest, "gc", "job")["passed"], self.total("gc"))
        count = len(self.suites("gc")["interop"])
        grid(record(count, (1 << count) - 2, 1)).save(path)
        status = hardware.collect(self.root, "job")
        self.assertTrue(status["errors"])
        self.assertEqual(status["platforms"]["gc"]["status"], "Failed")
        grid(record()).save(path)
        self.assertTrue(hardware.collect(self.root, "job")["errors"])

    def test_emulator_report_must_come_from_same_run(self):
        dest, report, _, _ = self.prepared()
        hardware.write(dest / "capture.json", report)
        path = self.root / "emulator-gc/interop/reports/summary.json"
        emulator = baseline.read(path)
        emulator["runs"]["gc"]["id"] = "99999999"
        hardware.write(path, emulator)
        invalid = hardware.collect(self.root, "job")
        self.assertIn("different image", invalid["platforms"]["gc"]["error"])
        for summary in (self.root / "emulator-gc").glob("*/reports/summary.json"):
            summary.write_text("{}", encoding="ascii")
        (dest / "capture.json").unlink()
        missing = hardware.collect(self.root, "job")
        self.assertEqual(missing["platforms"]["gc"]["status"], "No device result")

    def test_illegal_clocks_stack_peak_and_checksum(self):
        for changed in (dict(peak_requested=0), dict(stack_touched=0), dict(stack_touched=7937),
                        dict(stage=0), dict(probe=513), dict(finish=520), dict(frame=2000)):
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                hardware.readings(self.metrics(**changed), "12345678", "gc")
        for lines in (self.metrics()[:-1], list(reversed(self.metrics())),
                      [self.metrics(stage=1025)[0], *self.metrics()[1:]]):
            with self.assertRaises(ValueError):
                hardware.readings(lines, "12345678", "gc")
        with self.assertRaises(ValueError):
            hardware.readings(self.metrics(), "11223344", "gc")


class BaselineTest(unittest.TestCase):
    def test_ram_includes_linker_padding_zero_fill_and_external_storage(self):
        sections = [{"address": 0x3000, "bytes": 96}, {"address": 0x1000, "bytes": 23}]
        exact = 8192 + 96 + 128 + 32 + 16
        for margin in (-1, 0, 1):
            row = ram.footprint(sections, heap=128, stack=32, reserved=16, budget=exact + margin)
            self.assertEqual(row["image"], 8192 + 96)
            self.assertEqual(row["remaining"], margin)
        with self.assertRaises(ValueError):
            ram.footprint(sections, heap=-1, stack=32, reserved=16, budget=exact)

    def test_ram_charges_a_fixed_arena_only_once(self):
        data = {"stack_touched": 512, "arena": 12288}
        external = dict(data, peak_requested=9000)
        fixed = dict(data, bss=12312)
        images = {"probe": external, "scene": external, "arena": fixed}

        def linked(path, *, linked):
            self.assertTrue(linked)
            return {"sections": [{"address": 0x10000, "bytes": 16384 if path.stem == "arena" else 4096}],
                    "sizes": {"bss": fixed["bss"] if path.stem == "arena" else 0}}

        with mock.patch.object(baseline, "sections", side_effect=linked):
            rows = ram.probes(Path("."), images, reserved=32, budget=17000)
            self.assertEqual([r["total"] for r in rows.values()], [16928] * 3)
            external["peak_requested"] = 12289
            with self.assertRaisesRegex(ValueError, "allocator peak"):
                ram.probes(Path("."), images, reserved=32, budget=17000)

    def test_compare_ignores_run_ids_but_checks_memory_and_target(self):
        report = {"schema": baseline.SCHEMA, "platform": "ds", "cpu_model": {"target": "arm"},
                  "images": {"contract": {"ds": {"sizes": {"text": 12}}}}}
        other = json.loads(json.dumps(report))
        other["images"]["contract"]["ds"]["image_sha256"] = "different"
        self.assertFalse(baseline.compare(report, other))
        other["images"]["contract"]["ds"]["sizes"]["text"] += 1
        self.assertIn("contract", baseline.compare(report, other))
        other = json.loads(json.dumps(report))
        other["cpu_model"]["probes"] = {}
        self.assertIn("cpu_model", baseline.compare(report, other))
        other["platform"] = "wii"
        with self.assertRaisesRegex(ValueError, "different targets"):
            baseline.compare(report, other)


class MatrixTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    @staticmethod
    def write(path, data):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(data), encoding="utf-8")

    def test_every_case_name_has_a_row(self):
        names = [*(name for checks in hardware.CHECKS.values() for name in checks), *results.probes("gba"),
                 *(p.name for p in programs.inventory()), "game/luau", "test262/Math-1"]
        self.assertEqual({matrix.group(name) for name in names} - matrix.GROUPS.keys(), set())

    def test_a_run_needs_every_stage_of_every_console(self):
        for platform in console_targets.CATALOG:
            whole = platform in baseline.WHOLE_PROGRAM_CONSOLES
            steps = {stage: {"outcome": "success" if whole or stage not in baseline.WHOLE_PROGRAMS else "skipped"}
                     for stage in matrix.STAGES}
            self.write(self.root / f"emulator-{platform}/stages.json", steps)
        text, problems = matrix.artifacts(self.root)
        self.assertEqual(problems, [])
        self.assertIn("| SDK | OK | OK |", text)
        steps["services"]["outcome"] = "failure"
        steps["contract"]["outcome"] = "skipped"
        self.write(self.root / f"emulator-{platform}/stages.json", steps)
        self.write(self.root / "emulator-ds/stages.json", {})
        text, problems = matrix.artifacts(self.root)
        self.assertIn("**FAIL**", text)
        self.assertEqual(len(problems), len(matrix.STAGES) + 2)
        self.assertIn(f"{platform}: C ABI, math and traps: skipped", problems)

    def test_the_workflow_runs_every_stage(self):
        workflow = (HERE.parent.parent / ".github/workflows/consoles.yml").read_text(encoding="utf-8")
        for stage in matrix.STAGES:
            self.assertIn(f"\n        id: {stage}\n", workflow)

    def test_artifacts_keep_jobs_separate(self):
        for platform in ("ds", "gba"):
            ok = platform == "ds"
            run = {"cases": {"services/fifo": ok}, "first_error": 0 if ok else 1}
            self.write(self.root / f"emulator-{platform}/services/reports/summary.json", {"runs": {platform: run}})
        text, problems = matrix.artifacts(self.root)
        self.assertIn("| Managed services | 1/1 | **FAIL 0/1** | —", text)
        self.assertIn("emulator-gba/services/gba: services/fifo", text)
        self.assertIn("emulator-gba/services/gba: services/fifo (guest first error 1)", problems)

    def test_partial_and_missing_images_do_not_count_as_passed(self):
        base = self.root / "programs"
        self.write(base / "tests/index.json", [[{}, ["programs/pascal/score", "test262/a"]],
                                               [{}, ["test262/b", "probes/lua"]]])
        first = {"cases": {"programs/pascal/score": False, "test262/a": True}, "first_error": 5}
        self.write(base / "reports/summary.json", {"runs": {
            "batch-1/ds": first, "batch-1/gba": first, "batch-2/ds": {"error": "timeout <boot>"},
            "batch-2/gba": {"cases": {"test262/b": True, "probes/lua": True}, "first_error": 0}}})
        text, problems = matrix.summarize([base])
        self.assertIn("| Pascal | **FAIL 0/1** |", text)
        self.assertIn("batch-1/ds: programs/pascal/score", text)
        self.assertIn("| Test262 | 1/1 partial | 2/2 | —", text)
        self.assertIn("| Lua | ERR | 1/1 |", text)
        self.assertIn("timeout &lt;boot&gt;", text)
        self.assertEqual(len(problems), 3)


class SourcesTest(unittest.TestCase):
    """The generated and templated sources of the case batches."""

    def test_probe_programs_print_every_value_of_every_feature(self):
        with tempfile.TemporaryDirectory() as temp:
            written = list(probes.write(Path(temp)))
            self.assertEqual([language for language, *_ in written], list(feature_sources.LANGUAGES))
            for language, path, lines in written:
                self.assertTrue(path.is_file())
                features = feature_sources.programs()[language]
                self.assertTrue(set(features) <= set(feature_sources.EXPECTED))
                for feature in features:
                    values = feature_sources.expected(language, feature)
                    self.assertEqual(len(values), len(feature_sources.INPUTS))
                    at = lines.index(feature) + 1
                    self.assertEqual([float(v) for v in lines[at:at + len(values)]], [float(v) for v in values])
                text = "\n".join(str(line) for line in lines)
                self.assertEqual(probes.difference(text, lines), "")
                self.assertIn(str(lines[0]), probes.difference(text.replace(str(lines[0]), "x", 1), lines))

    def test_every_language_has_a_game_script_with_every_export(self):
        for suffix in feature_sources.LANGUAGES.values():
            text = (HERE / "game" / f"actor.{suffix}").read_text(encoding="utf-8")
            for symbol in game.SYMBOLS:
                self.assertRegex(text, rf"(?i)\b{symbol}\s*\(")
        rows = [(f"open{i}", f"main{i}", f"place{i}", f"step{i}", f"say{i}", f"fail{i}") for i in range(2)]
        client = game.render(rows)
        self.assertIn("extern Status place1(Context *, double, double, double *);", client)
        self.assertIn("{open0, main0, place0, step0, say0, fail0},", client)
        self.assertNotIn('#include "dynamic.h"', client)

    def test_the_service_checks_have_a_name_and_a_declaration_each(self):
        text = services.driver()
        self.assertIn("lumen_v1_record_new", text)
        self.assertEqual(text.count("codes[n++]"), len(services.CHECKS))

    def test_drivers_report_every_named_check(self):
        boundary = (HERE / "interop/driver.c").read_text(encoding="utf-8")
        for index in range(len(interop.CHECKS)):
            self.assertIn(f"codes[{index}] = ", boundary)
        self.assertIn(f"return {len(interop.CHECKS)};", boundary)
        # The last check is the trap itself, which the reporter counts.
        self.assertEqual(source_trap.DRIVER.count("codes["), len(source_trap.CHECKS) - 1)

    def test_the_trap_site_matches_the_generated_function(self):
        source = (HERE.parent.parent / "crates/lumen-llvm/examples/console_contract.rs").read_text(encoding="utf-8")
        self.assertIn(f'm.line_tables("{source_trap.SITE["file"]}")', source)
        self.assertIn(f"b.trap(0x{source_trap.TRAP:08x});", source)
        self.assertIn(f'on line {source_trap.SITE["line"]} of', source)

    def test_archive_services_are_additive_and_opt_in(self):
        parser = argparse.ArgumentParser()
        console_targets.service_options(parser)
        self.assertEqual(parser.parse_args([]).services, [])
        self.assertEqual(parser.parse_args(["--storage", "--calls"]).services, ["storage", "calls"])
        every = parser.parse_args(["--" + name for name in services.SERVICES])
        self.assertEqual(tuple(every.services), services.SERVICES)
        wanted = set(console_targets.RUNTIME_SERVICES.values())
        self.assertEqual(set(parser.parse_args(["--" + name for name in sorted(wanted)]).services), wanted)
        self.assertEqual(console_targets.missing_services(["dynamic-codecs"], []), ["dynamic-codecs"])
        self.assertEqual(console_targets.missing_services(["dynamic-codecs"], ["dynamic-decimal"]), [])
        self.assertEqual(console_targets.missing_services(["dynamic-codecs"], ["dynamic-normalize"]), ["dynamic-codecs"])
        needed = console_targets.runtime_services("runtime features: aot-json aot-normalize")
        self.assertEqual(needed, ["dynamic-codecs", "dynamic-normalize"])
        self.assertEqual(console_targets.missing_services(needed, ["dynamic-codecs"]), [])
        self.assertEqual(console_targets.missing_services(needed, ["dynamic-digest"]), [])
        self.assertEqual(console_targets.missing_services(needed, ["storage"]), needed)


class PacketTest(unittest.TestCase):
    def test_all_bytes_preserved_in_driver(self):
        data = bytes(range(256))
        source = packet.source("kernel", data)
        self.assertEqual(bytes(int(s, 16) for s in source.split("{")[1].split("}")[0].split(",")
                               if s.strip()), data)

    def test_missing_optional_results_add_no_passes(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            self.assertEqual(matrix.packet_results(path), "")
            out = path / "emulator-ds/packet"
            out.mkdir(parents=True)
            data = {"images": {"batch-1/ds": {"cases": {"packet/direct": True, "gc/count": True}},
                               "batch-2/ds": {"cases": {"packet/owned": False}}},
                    "delta": {"text": 100, "data": 20, "bss": 8}, "package": 200}
            (out / "measurement.json").write_text(json.dumps(data), encoding="utf-8")
            self.assertIn("| DS | Packed vs direct | 1/2 | 200 | +100 | +20 | +8 |", matrix.packet_results(path))
            data["images"]["batch-3/ds"] = {"cases": {"reload/state": True, "gc/control": True}}
            data.update(versions=900, reload_delta={"text": 20, "data": -4, "bss": 0})
            (out / "measurement.json").write_text(json.dumps(data), encoding="utf-8")
            self.assertIn("Reload vs packed | 1/1 | 900 | +20 | -4 | +0", matrix.packet_results(path))


class RuntimeTest(unittest.TestCase):


    def test_minimal_symbol_audit_catches_private_frame_driver(self):
        from negative_control import optional_symbol
        self.assertTrue(optional_symbol("_RNvNtNtCs6MrF1okJZg5_8lumen_vm7managed6resume5drive"))
        self.assertTrue(optional_symbol("_ZN8lumen_vm7managed6resume10last_owner17h1234567890abcdefE"))
        self.assertTrue(optional_symbol("lumen_v1_catch_f64"))
        self.assertTrue(optional_symbol("_ZN8lumen_vm8bytecode8portable7package6Module6decodeE"))
        self.assertTrue(optional_symbol("lumen_packet_probe"))
        self.assertFalse(optional_symbol("_ZN8lumen_vm7managed6record5driveE"))


    def test_profiles_reject_a_transitive_host_or_build_dependency(self):
        features = ("portable-interpreter",)
        line = "lumen-vm v0.1.0|portable-bytecode,portable-interpreter"
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(profiles, "run") as tool:
            tool.return_value = line
            profiles.dependencies(Path(tmp), features, {})
            self.assertIn("normal,build", tool.call_args.args)
            for extra in (",runtime", "\nllvm-sys v0.1|", "\nlumen-os v0.1|native"):
                tool.return_value = line + extra
                with self.assertRaisesRegex(ValueError, "unexpected"):
                    profiles.dependencies(Path(tmp), features, {})

class ProtocolTest(unittest.TestCase):


    def setUp(self):
        self.manifest = {"id": "12345678", "cases": ["one", "two", "three"]}

    def test_trap_label_uses_signed_relative_address(self):
        trap = 0x4c000201
        manifest = dict(self.manifest, expected_trap=trap, expected_site={"anchor": "probe"})
        for delta in (-8388608, -16, 0, 40, 8388607):
            data = (b"\xa7\x03" + record()[2:9] + delta.to_bytes(3, "big", signed=True)
                    + trap.to_bytes(4, "big"))
            data += bytes((sum(data) & 255, sum((i + 1) * b for i, b in enumerate(data)) & 255))
            self.assertEqual(results.validate(data, manifest)["pc_delta"], delta)
            self.assertIsNone(results.validate(data, self.manifest))

    def test_trap_requires_a_matching_full_width_code_and_bitmap(self):
        def trap_record(value, passed=7, code=0):
            data = b"\xa7\x02" + record(passed=passed, code=code)[2:12] + value.to_bytes(4, "big")
            return data + bytes((sum(data) & 255, sum((i + 1) * b for i, b in enumerate(data)) & 255))

        trap = 0x4c00010f
        manifest = dict(self.manifest, expected_trap=trap)
        self.assertIsNone(results.validate(trap_record(trap), self.manifest))
        self.assertIsNone(results.validate(record(), manifest))
        self.assertIsNone(results.validate(trap_record(trap & 255), manifest))
        self.assertIsNone(results.validate(trap_record(trap, 3, 253), manifest))
        wrong = results.validate(trap_record(123, 3, 253), manifest)
        self.assertEqual(wrong["trap"], 123)
        self.assertFalse(wrong["cases"]["three"])
        self.assertEqual(results.read_screen(grid(trap_record(trap)), manifest)["trap"], trap)

    def test_n32_extends_high_bit_words_at_the_boundary_only(self):
        ir = "\n".join([
            "declare i32 @set(ptr, i32, i32)",
            "declare i32 @llvm.ctpop.i32(i32)",
            "define i32 @f(i32 %x) {",
            "  %v = tail call i32 @set(ptr getelementptr (i8, ptr @data, i32 1), i32 -2031616, i32 %x)",
            "  %r = call i32 @llvm.ctpop.i32(i32 %v)",
            "  ret i32 %r", "}"])
        adjusted = console_targets.n32_abi(ir)
        self.assertIn("declare signext i32 @set(ptr, i32 signext, i32 signext)", adjusted)
        self.assertIn("define signext i32 @f(i32 signext %x)", adjusted)
        self.assertIn("tail call signext i32 @set", adjusted)
        self.assertIn("ptr @data, i32 1), i32 signext -2031616, i32 signext %x)", adjusted)
        self.assertIn("call i32 @llvm.ctpop.i32(i32 %v)", adjusted)
        self.assertEqual(console_targets.n32_abi(adjusted), adjusted)
        with self.assertRaisesRegex(ValueError, "extension"):
            console_targets.n32_abi("declare i32 @bad(i32 zeroext)")

    def test_wiiu_fixture_keeps_cpu_flags_and_rejects_crnand(self):
        target = console_targets.CATALOG["wiiu"]
        llvm = mock.Mock()
        console_targets.machine(llvm, target["triple"], target["cpu"], target["features"])
        llvm.Target.from_triple.return_value.create_target_machine.assert_called_once_with(
            cpu="750", features="-crbits", reloc="static")
        # A floating comparison, CR-NAND with nonzero operands and CR-NOR.
        words = [0xfc020000, 0x4e8221c2, 0x4e830842, 0x4c0001c2]
        self.assertEqual(list(console_targets.cemu_unsupported(words)), [4, 12])

    def test_mips1_delayed_register_write_after_call(self):
        from console_targets import mips1_calls
        # jal __nedf2; lw a1,36(fp) left the previous a1 visible to
        # __nedf2's first shift on a PlayStation.
        jal, jalr, lw = 0x0c005f49, 0x0320f809, 0x8fc50024
        self.assertEqual(list(mips1_calls([0, jal, lw, jalr, lw])), [4, 12])
        self.assertEqual(list(mips1_calls([lw, jal, 0, lw, jalr, 0x02202025])), [])

    def test_m68000_does_not_sign_extend_positive_word_constants(self):
        import m68000
        for word in (-1, 0, 32767, 32768, 0xd83d, 0xde42, 65535):
            line = f"$wa1 = MOV16ai {word}, implicit-def dead $ccr"
            widened = m68000.widen_address_moves(line)
            self.assertEqual(widened, line if word < 32768 else line.replace(
                "$wa1 = MOV16ai", "$a1 = MOV32ri"))
            self.assertEqual(m68000.widen_address_moves(widened), widened)

    def test_m68000_dynamic_stack_indices_keep_their_register(self):
        import m68000
        ir = """define ptr @address(ptr %src, i32 %i) {
  %0 = alloca [40 x i8], align 1
  %small = alloca i16, align 2
  %plain = getelementptr i8, ptr %small, i32 1
  %start = getelementptr i8, ptr %0, i32 20
  %at = getelementptr inbounds nuw i8, ptr %start, i32 %i
  %other = getelementptr [8 x i8], ptr %src, i32 0, i32 %i
  ret ptr %at
}
define ptr @nonlocal(ptr %0, i32 %i) {
  %at = getelementptr i8, ptr %0, i32 %i
  ret ptr %at
}"""
        lowered = m68000.protect_frame_indices(ir)
        self.assertIn('%lumen.frame.1 = call ptr asm "", "=a,0"(ptr %0)', lowered)
        self.assertIn('ptr %lumen.frame.1, i32 20', lowered)
        self.assertIn('ptr %0, i32 %i', lowered)
        self.assertEqual(lowered.count('call ptr asm'), 1)
        self.assertEqual(m68000.protect_frame_indices(lowered), lowered)

    def test_m68000_checked_product_uses_wide_builtin(self):
        import m68000
        ir = "\n".join(f"declare {{ i32, i1 }} @llvm.{sign}mul.with.overflow.i32(i32, i32) #3"
                       for sign in "us")
        lowered = m68000.expand_products(ir)
        self.assertNotIn("@llvm.", lowered)
        self.assertEqual(lowered.count("declare i64 @__muldi3"), 1)
        self.assertEqual(lowered.count("call i64 @__muldi3"), 2)
        for extend in ("sext", "zext"):
            self.assertIn(f"%expanded = {extend} i32 %low to i64", lowered)
        self.assertEqual(m68000.expand_products(lowered), lowered)
        with self.assertRaises(ValueError):
            m68000.expand_products("@llvm.umul.with.overflow.i32(")

    def test_console_catalog_rejects_mismatched_sdk_abis(self):
        import console_targets
        self.assertEqual(tuple(console_targets.CATALOG), cases.TARGETS)
        self.assertEqual(len(cases.TARGETS), 11)
        row = console_targets.CATALOG["n64"]
        for bad in (dict(cpu="mips2"), dict(slab_bytes=3), dict(emitter="unknown")):
            with self.assertRaises(ValueError):
                console_targets.validate("n64", dict(row, **bad))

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

    def test_negative_sdk_control_checks_actual_callback_result(self):
        names = ["module/shared-state", "sdk/borrowed-bytes"]
        verdicts = {name: True for name in results.probes("ds") + names}
        verdicts["sdk/borrowed-bytes"] = False
        report = {"runs": {"ds": {"first_error": 254, "cases": verdicts}},
                  "total": {"failed": 1, "errors": 0}}
        negative_control.verify(["ds"], 1, report, names)
        verdicts["sdk/borrowed-bytes"] = True
        verdicts["module/shared-state"] = False
        with self.assertRaises(ValueError):
            negative_control.verify(["ds"], 1, report, names)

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

    def test_only_an_emulator_that_did_not_start_the_guest_starts_again(self):
        starts = self.root / "starts"
        for quiet, begin, expected, status in [(1, True, 2, 0), (9, True, 2, 1), (0, False, 1, 1)]:
            starts.write_text("")
            code = (f"import time; from pathlib import Path; path = Path({str(starts)!r}); "
                    "count = len(path.read_text()); path.write_text('x' * (count + 1)); "
                    f"count < {quiet} and time.sleep(30); print('run title', flush=True); "
                    f"{begin} or time.sleep(30); print('LUMEN1:{record().hex()}', flush=True)")
            driver = {"kind": "log", "command": [sys.executable, "-B", "-c", code, "{image}"],
                      "start": {"log": "run title", "seconds": 3}}
            self.config.write_text(json.dumps({"ds": driver}), encoding="utf-8")
            self.invoke("--timeout", "8", status=status)
            self.assertEqual(len(starts.read_text()), expected)

    def test_profiles_are_temporary_and_logging_is_isolated(self):
        for preset, suffix, setting in [
                ("azahar", "azahar-emu/qt-config.ini", "Debug.Emulated:Debug"),
                ("cemu", "Cemu/settings.xml", "<logflag>131072</logflag>"),
                ("ppsspp", "ppsspp/PSP/SYSTEM/ppsspp.ini", "PrintfLevel = 4")]:
            emulators.enable_logging(self.root, preset)
            path = self.root / ".config" / suffix
            self.assertIn(setting, path.read_text(encoding="utf-8"))
            if preset == "ppsspp":
                config = configparser.ConfigParser()
                config.read(path, encoding="utf-8")
                self.assertEqual(config.getint("SystemParam", "PSPModel"), 0)
                self.assertTrue(config.getboolean("Log", "PrintfEnabled"))
                self.assertEqual(config.getint("Log", "PrintfLevel"), 4)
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


class ProgramsTests(unittest.TestCase):
    @unittest.skipUnless(programs.shutil.which("clang"), "host allocator check needs Clang")
    def test_host_heap_budget_counts_every_live_allocation(self):
        source = """
#include "hosted.h"
int main(void) {
    void *first = console_alloc(32, 8);
    if (!first) return 1;
    ((unsigned char *)first)[0] = 77;
    if (console_alloc(33, 8) || console_alloc(SIZE_MAX, 8)) return 2;
    if (heap_live != 32 || heap_peak != 32 || heap_refused != 2) return 3;
    void *second = console_alloc(32, 32);
    if (!second || (uintptr_t)second % 32 || heap_live != 64) return 4;
    console_free(second, 32, 32);
    if (((unsigned char *)first)[0] != 77) return 5;
    console_free(first, 32, 8);
    void *again = console_alloc(64, 16);
    if (!again) return 6;
    console_free(again, 64, 16);
    return heap_live != 0 || heap_peak != 64 || heap_refused != 2;
}
"""
        with tempfile.TemporaryDirectory() as folder:
            exe = Path(folder) / ("budget.exe" if sys.platform == "win32" else "budget")
            subprocess.run(["clang", "-O2", "-DLUMEN_PROGRAM_HEAP=64", "-I", programs.PROGRAMS,
                            "-x", "c", "-", "-o", exe], input=source, text=True, timeout=60, check=True)
            subprocess.run([exe], timeout=10, check=True)

    def test_macos_host_stack_is_independent_of_other_installed_linkers(self):
        tools = programs.Toolchain(Path("lumen"), "clang", "runtime.a", "driver.o", Path("."), None, "", {})
        with mock.patch.object(sys, "platform", "darwin"), mock.patch.object(programs.shutil, "which", return_value="ld.lld"):
            command = tools.link_command("program.o", "program")
            self.assertIn("-Wl,-stack_size,0x1000000", command)
            self.assertNotIn("-fuse-ld=lld", command)
            tools.wasm = True
            self.assertNotIn("-Wl,-stack_size,0x1000000", tools.link_command("program.o", "program"))

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def write(self, rel, text="x"):
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
        return path

    def result(self, status, detail="", groups=(), language="python", name="p", origin="acceptance", operation=""):
        return programs.Result(language, name, origin, status, detail, "", operation, tuple(groups))

    def test_discovery_skips_private_files_and_other_systems(self):
        self.write("a.py", "print(1)")
        self.write("a.out", "1\n")
        self.write("_helper.py")
        self.write("sub/b.py", "# corpus: only plan9\n")
        self.write("sub/c.py", "# corpus: only linux\n")
        found = programs.discover("python", self.root, ".py", True, "linux")
        self.assertEqual([p.name for p in found], ["corpus/python/a", "corpus/python/sub/c"])
        self.assertEqual(found[0].recorded, self.root / "a.out")
        self.assertIsNone(found[1].recorded)
        flat = programs.discover("python", self.root, ".py", False, "linux")
        self.assertEqual([p.name for p in flat], ["corpus/python/a"])
        self.assertEqual(programs.discover("python", self.root / "missing", ".py", True), [])

    def test_gdscript_keeps_only_successful_transcripts(self):
        self.write("ok.gd")
        self.write("ok.out", "GDTEST_OK\nhello\n")
        self.write("bad.gd")
        self.write("bad.out", "GDTEST_ANALYZER_ERROR\n")
        self.write("none.gd")
        self.write("util.notest.gd")
        self.write("util.notest.out", "GDTEST_OK\n")
        found = programs.discover("gdscript", self.root, ".gd", True)
        self.assertEqual([p.name for p in found], ["corpus/gdscript/ok"])
        self.assertIsNone(found[0].recorded)

    def test_acceptance_programs_cover_every_language_and_row(self):
        found = programs.acceptance()
        listed = {p.path.relative_to(programs.PROGRAMS).as_posix() for p in found}
        on_disk = {p.relative_to(programs.PROGRAMS).as_posix() for lang in programs.LANGUAGES
                   for p in (programs.PROGRAMS / lang).glob("*") if p.is_file()}
        self.assertEqual(listed, on_disk)
        self.assertEqual({p.language for p in found}, set(programs.LANGUAGES))
        self.assertEqual(len({p.name for p in found}), len(found))
        for p in found:
            self.assertEqual(p.path.suffix.lstrip("."), programs.SUFFIX[p.language])
            self.assertTrue(p.groups and set(p.groups) <= set(programs.GROUPS))

    def test_acceptance_rejects_unknown_programs_and_groups(self):
        self.write("python/a.py")
        self.write("acceptance.json", json.dumps({"python/b.py": {"groups": ["text"]}}))
        with self.assertRaisesRegex(ValueError, "names no program"):
            programs.acceptance(root=self.root)
        self.write("acceptance.json", json.dumps({"python/a.py": {"groups": ["magic"]}}))
        with self.assertRaisesRegex(ValueError, "unknown operation groups"):
            programs.acceptance(root=self.root)

    def test_select_filters_languages_origin_and_limit(self):
        items = [programs.Program(lang, f"{origin}/{lang}/{i}", Path(f"{i}"), origin)
                 for lang in ("python", "luau") for origin in ("acceptance", "corpus") for i in range(3)]
        self.assertEqual(len(programs.select(items)), 12)
        self.assertEqual({p.language for p in programs.select(items, ["luau"])}, {"luau"})
        self.assertEqual({p.origin for p in programs.select(items, origins=["corpus"])}, {"corpus"})
        self.assertEqual(len(programs.select(items, limit=2)), 8)
        self.assertEqual([p.name for p in programs.select(items, filters=["python/1", "luau/2"], origins=["corpus"])],
                         ["corpus/python/1", "corpus/luau/2"])

    def test_operation_and_group_of_a_refusal(self):
        self.assertEqual(programs.operation_of("cannot lower operation `GetField` of main"), "GetField")
        self.assertEqual(programs.operation_of("a.py:12:3: unsupported feature 12 of x"), "unsupported feature N of x")
        self.assertEqual(programs.operation_of("error: unsupported 'Await' here"), "Await")
        self.assertEqual(programs.group_of("Yield"), "suspension")
        self.assertEqual(programs.group_of("GetIndex"), "collections")
        self.assertEqual(programs.group_of("module image"), "other")
        self.assertEqual(programs.group_of("Throw"), "exceptions")

    def test_compile_outcomes(self):
        run = programs.Run
        self.assertIsNone(programs.classify_compile(run(0)))
        self.assertEqual(programs.classify_compile(run(None, timed_out=True))[0], programs.TIMEOUT)
        status, detail = programs.classify_compile(run(1, stderr="warning: x\nerror: cannot export `Foo`\n  --> a"))
        self.assertEqual((status, detail), (programs.REFUSED, "cannot export `Foo`"))
        self.assertEqual(programs.classify_compile(run(101, stderr="thread panicked at x"))[0], programs.CRASH)
        self.assertEqual(programs.classify_compile(run(1, stderr=""))[1], "exit 1")

    def test_native_run_outcomes(self):
        run = programs.Run
        hosted = run(0, b"1\r\n2\r\n")
        self.assertEqual(programs.classify_run(run(0, b"1\n2\n"), hosted), (programs.PASS, ""))
        self.assertEqual(programs.classify_run(run(0, b"1\n3\n"), hosted)[0], programs.MISMATCH)
        self.assertIn("line 2", programs.classify_run(run(0, b"1\n3\n"), hosted)[1])
        self.assertEqual(programs.classify_run(run(1, b"1\n2\n", "boom"), hosted)[0], programs.MISMATCH)
        failing = run(1, b"out\n")
        self.assertEqual(programs.classify_run(run(1, b"out\n"), failing), (programs.PASS, ""))
        self.assertEqual(programs.classify_run(run(77, stderr="unsupported call"), hosted),
                         (programs.REFUSED, "unsupported call"))
        for status in (134, 139, -11, 0xC0000005, 70):
            self.assertEqual(programs.classify_run(run(status), hosted)[0], programs.CRASH)
        self.assertEqual(programs.classify_run(run(None, timed_out=True), hosted)[0], programs.TIMEOUT)

    def test_short_diff_reports_the_first_difference(self):
        self.assertEqual(programs.short_diff(b"a\nb", b"a\nb"), "")
        self.assertEqual(programs.short_diff(b"a\nb", b"a\nc"), "line 2: expected 'b', got 'c'")
        self.assertEqual(programs.short_diff(b"a", b"a\nb"), "line 2: expected '<end>', got 'b'")
        self.assertLessEqual(len(programs.clip("x" * 5000)), 903)

    def test_capability_statuses(self):
        cap = programs.capability
        self.assertEqual(cap(2, 2, 0, 0), "general")
        self.assertEqual(cap(2, 2, 1, 0), "restricted")
        self.assertEqual(cap(1, 2, 1, 0), "restricted")
        self.assertEqual(cap(0, 2, 2, 0), "unsupported")
        self.assertEqual(cap(0, 0, 0, 0), "unverified")
        self.assertEqual(cap(0, 2, 0, 2), "unverified")
        self.assertEqual(cap(0, 2, 1, 1), "unverified")
        self.assertEqual(cap(1, 2, 0, 1), "restricted")
        self.assertEqual(cap(0, 0, 1, 0), "unsupported")

    def test_capabilities_come_from_results(self):
        R, P = self.result, programs
        results = [
            R(P.PASS, groups=["text", "calls"]),
            R(P.REFUSED, "cannot lower operation `Yield`", groups=["suspension"], name="q"),
            R(P.PASS, groups=["collections"], language="luau"),
            R(P.REFUSED, "unsupported `SetIndex`", language="luau", origin="corpus", name="c"),
            R(P.SKIPPED, "no clang", groups=["text"], language="pascal"),
        ]
        report = P.capabilities(results)
        self.assertEqual(report["python"]["text"]["status"], "general")
        self.assertEqual(report["python"]["suspension"]["status"], "unsupported")
        self.assertEqual(report["python"]["control"]["status"], "unverified")
        self.assertEqual(report["luau"]["collections"]["status"], "restricted")
        self.assertEqual(report["pascal"]["text"]["status"], "unverified")
        self.assertEqual(set(report), set(P.LANGUAGES))
        self.assertTrue(all(set(groups) == set(P.GROUPS) for groups in report.values()))

    def test_refusals_are_grouped_by_operation_and_sorted(self):
        R, P = self.result, programs
        results = [R(P.REFUSED, "cannot lower operation `Await`", name="a"),
                   R(P.REFUSED, "cannot lower operation `GetField`", name="b", language="luau"),
                   R(P.REFUSED, "x.py:3: cannot lower operation `GetField`", name="c"),
                   R(P.PASS, name="d")]
        rows = P.refusal_groups(results)
        self.assertEqual([(r["operation"], r["count"]) for r in rows], [("GetField", 2), ("Await", 1)])
        self.assertEqual(rows[0]["languages"], ["luau", "python"])
        lines = "\n".join(P.summary_lines(results))
        self.assertIn("GetField", lines)
        self.assertIn("python", lines)

    def test_acceptance_failures_are_called_out(self):
        R, P = self.result, programs
        lines = P.summary_lines([R(P.MISMATCH, "line 1", name="programs/python/x"), R(P.MISMATCH, name="corpus/y", origin="corpus")])
        self.assertEqual(sum(line.startswith("ACCEPTANCE") for line in lines), 1)

    def test_report_round_trips(self):
        R, P = self.result, programs
        document = P.report_document([R(P.PASS, groups=["text"]), R(P.REFUSED, "unsupported `Yield`", name="q")], "abc", "linux")
        path = self.write("report.json", json.dumps(document))
        caps = P.read_capabilities(path)
        self.assertEqual(caps["python"]["text"]["status"], "general")
        self.assertIn("| python |", "\n".join(P.capability_table(caps)))
        document["capabilities"]["python"]["text"]["status"] = "great"
        path.write_text(json.dumps(document), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "invalid capability report"):
            P.read_capabilities(path)

    def test_capabilities_of_several_reports_are_of_all_their_results(self):
        R, P = self.result, programs
        paths = [self.write(f"report-{n}.json", json.dumps(P.report_document([R(status, detail, groups=["text"], name=str(n))], "abc", "linux")))
                 for n, (status, detail) in enumerate([(P.PASS, ""), (P.REFUSED, "unsupported `Yield`")])]
        self.assertEqual(P.read_capabilities(*paths)["python"]["text"]["status"], "restricted")

    def test_only_what_is_not_known_fails_a_run(self):
        R, P = self.result, programs
        results = [R(P.MISMATCH, origin="corpus", name="old"), R(P.PASS, origin="corpus", name="fixed"),
                   R(P.PASS, origin="corpus", name="slow"), R(P.CRASH, origin="corpus", name="new"),
                   R(P.CRASH, name="ours"), R(P.PASS, origin="corpus", name="fine"),
                   R(P.CRASH, origin="corpus", name="worse")]
        known = {"old": P.MISMATCH, "fixed": P.CRASH, "slow": P.TIMEOUT, "ours": P.CRASH, "worse": P.MISMATCH}
        lines = P.surprises(results, known)
        self.assertEqual([line.split(":")[0:2] for line in lines],
                         [["FIXED", " fixed passes, take it from known.json"], ["NEW crash", " new"], ["NEW crash", " ours"],
                          ["CHANGED mismatch to crash", " worse"]])
        path = self.root / "known.json"
        P.record_known([P.report_document(results, "abc", "linux")], path)
        self.assertEqual(P.read_known("linux", path), {"new": P.CRASH, "old": P.MISMATCH, "worse": P.CRASH})
        self.assertEqual(P.read_known("darwin", path), {})
        left, slow = P.leave_slow(results, known)
        self.assertEqual([p.name for p in results if p not in left], ["slow"])
        self.assertEqual([(r.name, r.status) for r in slow], [("slow", P.TIMEOUT)])
        self.assertEqual(P.surprises(slow, known), [])

    def test_shards(self):
        self.assertEqual(programs.shard("2/4"), (2, 4))
        for wrong in ("0/4", "5/4", "2", "a/b"):
            with self.assertRaises(argparse.ArgumentTypeError):
                programs.shard(wrong)

    def test_source_stamp_follows_the_inputs(self):
        file = self.write("src/lib.rs", "one")
        self.write("src/note.txt", "ignored")
        before = programs.source_stamp([self.root / "src"], self.root)
        self.assertEqual(before, programs.source_stamp([self.root / "src"], self.root))
        (self.root / "src/note.txt").write_text("changed", encoding="utf-8")
        self.assertEqual(before, programs.source_stamp([self.root / "src"], self.root))
        file.write_text("longer text", encoding="utf-8")
        self.assertNotEqual(before, programs.source_stamp([self.root / "src"], self.root))

    def test_hosted_outputs_are_cached_by_digest(self):
        cache = programs.Hosted(self.root / "hosted")
        key = programs.digest("tool", "python", b"print(1)")
        self.assertNotEqual(key, programs.digest("tool", "python", b"print(2)"))
        self.assertNotEqual(programs.digest("ab", "c"), programs.digest("a", "bc"))
        self.assertIsNone(cache.get(key))
        cache.put(key, programs.Run(None, b"", "", True))
        self.assertIsNone(cache.get(key))
        cache.put(key, programs.Run(3, b"out\r\n\xff", "err"))
        run = cache.get(key)
        self.assertEqual((run.status, run.stdout, run.stderr), (3, b"out\r\n\xff", "err"))

    def test_console_driver_embeds_each_program(self):
        text = programs.render_driver([("p0_open", "p0_main", b"hi\n", False), ("p1_open", "p1_main", b"", True)], (7, 3))
        self.assertIn("#define LUMEN_PROGRAM_LIVE 7u", text)
        self.assertIn("{p0_open, p0_main, expected_0, 3u, 0u},", text)
        self.assertIn("{p1_open, p1_main, expected_1, 0u, 1u},", text)
        self.assertIn("expected_0[] = {104, 105, 10}", text)
        self.assertIn("expected_1[] = {0}", text)
        self.assertNotIn('#include "dynamic.h"', text)
        self.assertNotIn("/* PROGRAMS */", text)
        self.assertIn("lumen_v1_set_output", text)
        with self.assertRaisesRegex(ValueError, "needs a program"):
            programs.render_driver([])

    def test_service_option_and_compile_command(self):
        parser = argparse.ArgumentParser()
        console_targets.service_options(parser)
        self.assertEqual(parser.parse_args(["--dynamic"]).services, ["dynamic"])
        command = programs.compile_command("lumen", "a.py", "a.o", "obj")
        self.assertEqual(command[:2], ["lumen", "compile"])
        self.assertIn("--llvm-dynamic", command)
        self.assertNotIn("--llvm-console", command)
        self.assertNotIn("--keep-source", programs.compile_command("lumen", "a.js", "a.o", "obj"))
        self.assertIn("--keep-source", programs.compile_command("lumen", "a.js", "a.o", "obj", keep_source=True))
        self.assertEqual(programs.compile_command("lumen", "a.py", "a.bc", "llvm-bc", console=True)[-4:],
                         ["--llvm-console", "portable", "--llvm-opt", "size"])

    def test_webassembly_modules_link_the_archive_of_their_services(self):
        lumen, entry = self.write("lumen-cli", "compiler"), self.write("a.js", "print(1)")
        links = []

        def process(command, timeout, **_):
            command = [str(part) for part in command]
            Path(command[command.index("-o") + 1]).write_bytes(b"wasm")
            if command[1] != "compile":
                links.append(command)
            return mock.Mock(status=0, stderr="")

        with mock.patch.object(programs, "run_process", process), \
                mock.patch.object(programs, "runtime_archive", return_value=Path("runtime.a")) as archive, \
                mock.patch.object(programs.shutil, "which", return_value="tool"), \
                mock.patch("sys.stdout", new_callable=io.StringIO) as shown:
            self.assertEqual(wasm.main([str(entry), "--lumen", str(lumen), "--out", str(self.root / "out"),
                                        "--target-dir", str(self.root / "target")]), 0)
        self.assertTrue(archive.call_args.kwargs["wasm"])
        self.assertIn("runtime.a", links[0])
        self.assertIn("a.wasm (4 bytes)", shown.getvalue())


if __name__ == "__main__":
    unittest.main()
