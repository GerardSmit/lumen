"""Host-only tests. No SDK, console or emulator installation required."""
import configparser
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

import argparse
import baseline
import calls
import suspension
import console_targets
import cases
import conformance
import originals
import output
import packet
import programs
import suite_inventory
import ci
import emulators
import feature_report
import feature_sources
import features
import hardware
import library
import managed
import managed_inputs
import storage
import matrix
import profiles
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


class CoverageTest(unittest.TestCase):
    def test_inventory_and_profiles_cover_exactly_the_source_programs(self):
        pins, pending, projection = conformance.check_plans()
        self.assertEqual(len(projection), 88)
        self.assertEqual(sum(projection.values()), 6814)
        self.assertGreater(pins["test262"]["count"], len(projection))
        self.assertGreater(pending["javascript", "test262"], 0)
        self.assertEqual(set(conformance.TARGETS), set(cases.TARGETS))

    def test_inventory_never_accepts_duplicate_ids_or_path_aliases(self):
        for names in (["x", "x"], ["../x"], ["."], ["a//b"], ["a\\b"], ["  x"]):
            with self.assertRaises(ValueError):
                suite_inventory.identities(names)
        with self.assertRaisesRegex(ValueError, "duplicate key"):
            suite_inventory.unique([("a", 1), ("a", 2)])

    def test_classification_changes_need_an_explicit_pin_and_endian_pair(self):
        names = {"b", "c"}
        policy = {"required": {"b": ["ds", "gc"]}, "excluded": {},
                  "not_yet": suite_inventory.digest(suite_inventory.encode(["c"]))}
        self.assertEqual(conformance.classify("test", names, policy), 1)
        for changed in ({"b", "c", "extra"}, {"b", "d"}, {"c"}):
            with self.assertRaises(ValueError):
                conformance.classify("test", changed, policy)
        for bad in (["gc"], ["ds", "gc", "unknown"], ["ds", "gc", "ds"]):
            with self.assertRaisesRegex(ValueError, "endian pair"):
                conformance.classify("test", names, dict(policy, required={"b": bad}))

    def test_missing_failed_skipped_or_timed_out_are_not_a_pass(self):
        policy = {"required": {"x": ["ds", "gc"]}, "excluded": {}}
        for verdict in (False, None, "skip", "timeout", 1):
            rows = {("x", "ds"): True}
            if verdict is not None:
                rows["x", "gc"] = verdict
            counts = conformance.suite_results(policy, rows, {})
            self.assertEqual(counts["assignments"], 2)
            self.assertEqual(counts["passed"], 1)
            self.assertEqual(counts["missing_or_failed"], 1)

    def test_exclusion_requires_review_and_exact_compiler_refusal(self):
        rule = {"reason": "dynamic module", "diagnostic": "unsupported runtime import"}
        policy = {"required": {}, "excluded": {"x": rule}, "not_yet": suite_inventory.digest(b"")}
        with self.assertRaisesRegex(ValueError, "review"):
            conformance.classify("test", {"x"}, policy)
        rule["review"] = "https://example.invalid/review/1"
        self.assertEqual(conformance.classify("test", {"x"}, policy), 0)
        with self.assertRaisesRegex(ValueError, "overlap"):
            conformance.classify("test", {"x"}, dict(policy, required={"x": ["ds", "gc"]}))
        refusal = {"status": "unsupported", "diagnostic": rule["diagnostic"]}
        for row in ({}, dict(refusal, status="error"), dict(refusal, diagnostic="other")):
            self.assertEqual(conformance.suite_results(policy, {}, {"x": row})["unverified_exclusions"], 1)
        self.assertEqual(conformance.suite_results(policy, {}, {"x": refusal})["unverified_exclusions"], 0)

    def test_projection_accounts_for_every_case_including_refusals(self):
        data = {"cases": [{"name": "test262-numeric/a", "checks": [1]}],
                "skipped": [{"name": "test262-numeric/b", "reason": "needs modules"}]}
        with mock.patch.object(conformance, "load", return_value=({}, {"test262": {"a", "b"}})), \
                mock.patch.object(conformance, "read", return_value={"a": 1}):
            conformance.check_projection(data)
            with self.assertRaisesRegex(ValueError, "duplicate"):
                conformance.check_projection(dict(data, cases=data["cases"] * 2))
            with self.assertRaisesRegex(ValueError, "changed"):
                conformance.check_projection(dict(data, skipped=[]))
            data["cases"][0]["checks"].clear()
            with self.assertRaisesRegex(ValueError, "changed"):
                conformance.check_projection(data)

    def test_projection_cannot_replace_an_original_guest_result(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            (folder / "reports").mkdir()
            (folder / "reports/summary.json").write_text(json.dumps({
                "runs": {"ds": {"cases": {"test262-numeric/a": True}}}}))
            self.assertEqual(conformance.projection_results({"ds": (folder, None)}, {"a": 1}), {"ds": []})
            self.assertEqual(conformance.reference_results(folder, "build", {}), ({}, {}))


    def test_literal_call_contract_and_surviving_math_requirements(self):
        key, spec = next(iter(originals.selection("gc").items()))
        native = dict(binding="assert.sameValue", symbol=originals.IMPORT["symbol"],
                      declaration=originals.DECLARATION, ownership="borrowed",
                      unwind=False, callback=False, may_poll=False)
        exports = [dict(e, params=[], result="F64", requires=[native["symbol"]])
                   for e in originals.entries(key, spec)]
        exports[-1]["requires"].append("lumen_math_js_round")
        abi = dict(imports=list(exports[-1]["requires"]), native=[native], exports=exports,
                   calling_convention="C")
        originals.validate_abi(key, spec, abi)
        for override in (dict(callback=True), dict(ownership="value"), dict(may_poll=True),
                         dict(unwind=True), dict(declaration="uint32_t f(double,double);")):
            with self.assertRaisesRegex(ValueError, "invalid script imports"):
                originals.validate_abi(key, spec, dict(abi, native=[dict(native, **override)]))
        for bad in ([native["symbol"]], [native["symbol"], "unknown_function"]):
            with self.assertRaises(ValueError):
                originals.validate_abi(key, spec, dict(abi, imports=bad))

    def test_original_script_targets_modes_and_assertions(self):
        for platform in cases.TARGETS:
            chosen = {k: spec for k, spec in originals.selection(platform).items() if k.startswith("set-")}
            expected = 124 if platform in {"ds", "gc"} else 18
            work = [row for spec in chosen.values() for row in spec["scripts"]]
            self.assertEqual(len(work), 2 * expected)
            self.assertEqual(sum(row["assertions"] for row in work), 868 if expected == 124 else 254)
            for lang in ("javascript", "typescript"):
                selected = {row["test"] for row in work if row["language"] == lang}
                self.assertEqual(len(selected), expected)
                self.assertEqual(selected, {k for k, targets in feature_sources.PLANS[lang]["suites"]["test262"]["required"].items()
                                            if platform in targets})
            for key, spec in chosen.items():
                rows = list(originals.rows(key, spec))
                entries = list(originals.entries(key, spec))
                self.assertLessEqual(len(rows) + len(results.probes(platform)), 64)
                self.assertEqual(len({entry["symbol"] for entry in entries}), 2 * len(rows))
                self.assertEqual([entry["script"] for entry in entries], ["default", "strict"] * len(rows))

    def test_output_controls_and_oracles_are_separate_from_originals(self):
        for platform in cases.TARGETS:
            by_key = {k: spec for k, spec in originals.selection(platform).items()
                      if k.startswith("lines-") and originals.language(spec) in output.IMPORTS}
            self.assertEqual(len(by_key), 2)
            self.assertEqual(sum(originals.checks(k, v) for k, v in by_key.items()), 11)
            self.assertEqual({row["stdout"] for v in by_key.values() for row in v["scripts"]},
                             {"0\n1\n2\n3\n4\n", "42\n7\n"})
            for key, spec in by_key.items():
                self.assertEqual(len(spec["scripts"]), 1)
                self.assertEqual(len(list(originals.entries(key, spec))), 2)
                c = originals.driver(key, spec)
                if originals.language(spec) == "cil":
                    self.assertIn("52, 50, 10, 55, 10", c)
                self.assertEqual(c.count("codes[n++]"), 2)
                self.assertTrue(all(not row.get("script") for row in originals.entries(key, spec)))

    def test_program_rows_include_status_diagnostics_and_independent_bounds(self):
        for platform in cases.TARGETS:
            (key, spec), = [(k, v) for k, v in originals.selection(platform).items()
                            if k.startswith("lines-python-")]
            self.assertEqual(len(spec["scripts"]), 5)
            self.assertEqual({row["status"] for row in spec["scripts"]}, {1, 3})
            rows = list(output.records(key, spec))
            self.assertTrue(rows[0][0].startswith("harness/"))
            self.assertIn("A\0é", rows[0][1]["stdout"])
            self.assertEqual(rows[0][1]["status"], 0)
            self.assertTrue(all(name.startswith("original/python/python/") for name, _ in rows[1:]))
            expected = sum(len(row["stdout"].splitlines()) + bool(row["diagnostic"]) + 1 for _, row in rows)
            self.assertEqual(originals.checks(key, spec), expected)
            driver = originals.driver(key, spec)
            self.assertEqual(driver.count("codes[n++] = check_stream"), len(rows))
            self.assertIn("65, 0, 195, 169", driver)
            self.assertNotIn("unreachable", driver)

    def test_pascal_stream_uses_the_corpus_file_and_exact_signed_values(self):
        for platform in cases.TARGETS:
            (key, spec), = [(k, v) for k, v in originals.selection(platform).items()
                            if k.startswith("lines-pascal-")]
            row, = spec["scripts"]
            self.assertEqual(row["stdout"], (output.local_root("pascal") / "operators.out").read_text(encoding="utf-8"))
            self.assertEqual(len(row["stdout"].splitlines()), 23)
            self.assertEqual(originals.checks(key, spec), 28)
            self.assertEqual(row["stream"], {"out": "out", "integer": "integer"})
            self.assertNotIn("err", {i["binding"] for i in output.imports(spec)})
            self.assertEqual(row["status"], 0)

    def test_pascal_runtime_integers_never_round_through_a_double(self):
        import numeric_reference
        with tempfile.TemporaryDirectory() as work:
            for lang, name, (path, _, args, result) in features.fixtures(Path(work), "pascal"):
                if not feature_sources.integer_probe(lang, name):
                    continue
                self.assertEqual((args, result), (["I64", "I64"], "I64"))
                source = numeric_reference.hosted(path.read_text(encoding="utf-8"), lang, name)
                self.assertIn("probe(-3, 1)", source)
                self.assertNotIn(".0", source)
                for n in feature_sources.expected(lang, name):
                    self.assertIs(type(n), int)
                    cases.word(result, n)
        self.assertIn(9223372036854775806, feature_sources.expected("pascal", "logical_shift"))
        self.assertIn(-9223372036854775808, feature_sources.expected("pascal", "minimum_quotient"))

    def test_program_status_is_not_a_boolean_or_an_unterminated_diagnostic(self):
        for data in ({"status": True}, {"status": 256}, {"status": -1},
                     {"stdout": "partial"}, {"diagnostic": "partial"}, {"integer": "False"}):
            contract = dict(output.CONTROL_OUTCOME["python"], **data)
            with self.assertRaisesRegex(ValueError, "script output contract"):
                output.program("python", None, "main", contract)

    def test_stream_abi_requires_synchronous_borrow_and_exact_services(self):
        key, spec = next((k, v) for k, v in originals.selection("ds").items() if k.startswith("lines-python-"))
        native = []
        for imp in output.imports(spec):
            ty = "const uint8_t *, uint32_t" if imp["params"] == ["bytes"] else "int64_t"
            native.append(dict(imp, unwind=False, callback=False, may_poll=False, ownership="borrowed",
                               declaration=f"void {imp['symbol']}({ty});"))
        exports = [dict(item, params=[], result="I32", requires=[output.SINKS[k]["symbol"] for k in item["stream"]])
                   for item in originals.entries(key, spec)]
        abi = dict(imports=[imp["symbol"] for imp in native], native=native, exports=exports, calling_convention="C")
        originals.validate_abi(key, spec, abi)
        for problem in ({"unwind": True}, {"callback": True}, {"may_poll": True}, {"ownership": "value"}):
            changed = [dict(native[0], **problem), *native[1:]]
            with self.assertRaisesRegex(ValueError, "wrong output declaration"):
                originals.validate_abi(key, spec, dict(abi, native=changed))
        for problem in ({"result": "void"}, {"stream": {}}, {"requires": []}):
            changed = [dict(exports[0], **problem), *exports[1:]]
            with self.assertRaisesRegex(ValueError, "unexpected output export"):
                originals.validate_abi(key, spec, dict(abi, exports=changed))

    def test_stream_trace_normalization_preserves_non_traceback_errors_and_status(self):
        for raw, expected in [(b"problem\r\n", "problem\n"),
                              (b"other\none\n", "other\none\n"),
                              (b"Traceback (most recent call last):\n  File...\nValueError: x\n", "ValueError: x\n")]:
            with mock.patch.object(output.subprocess, "run",
                                   return_value=subprocess.CompletedProcess([], 3, b"one\r\ntwo\n", raw)):
                self.assertEqual(output.process_outcome("python", traceback=True), dict(
                    status=3, stdout="one\ntwo\n", diagnostic=expected))

    def test_language_matrix_uses_disjoint_modules_and_real_assignments(self):
        jobs = originals.matrix()["include"]
        self.assertEqual([job["language"] for job in jobs], list(feature_sources.LANGUAGES))
        active = {job["language"] for job in jobs if job["originals"]}
        self.assertEqual(active, {originals.language(spec) for spec in originals.planned().values()})
        for key, spec in originals.planned().items():
            lang = originals.language(spec)
            self.assertIn("-" + lang + "-", key)
            self.assertTrue(all(extension == feature_sources.LANGUAGES[lang]
                                for _, extension, *_ in originals.rows(key, spec)))
        with self.assertRaises(ValueError):
            originals.language({"scripts": [{"language": "cil"}, {"language": "gdscript"}]})

    def test_failed_language_keeps_dense_batches_and_fails_required_count(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            platform = "gba"

            def build(_, dest, key, spec, target, build):
                if originals.language(spec) == "typescript":
                    raise subprocess.CalledProcessError(-6, "llc")
                (dest / target).mkdir(parents=True)
                for name in originals.INPUTS:
                    (dest / name).write_bytes(b"fixture")
                for name in ("cases.o", "driver.o"):
                    (dest / target / name).write_bytes(b"object")

            with mock.patch.object(originals, "build_set", side_effect=build):
                batches = originals.emit(folder / "prepared", folder, platform, "v1")
            expected = originals.selection(platform)
            ready = originals.available(folder, platform, "v1")
            self.assertEqual(list(ready), [f.name for f in batches])
            self.assertEqual(set(expected) - set(ready), {k for k in expected if "-typescript-" in k})
            self.assertTrue(results.check_plan([results.expected(f) for f in batches]))
            count = sum(len(v["scripts"]) for v in ready.values())
            with mock.patch.object(originals, "evidence", return_value={i: {"passed": True} for i in range(count)}):
                self.assertFalse(originals.complete(folder, platform, "v1"))
            with self.assertRaisesRegex(ValueError, "preparation"):
                originals.available(folder, platform, "v2")
            with mock.patch.object(hardware, "suites", return_value=["conformance"]), \
                    mock.patch.object(results, "image_plan", return_value=[None]):
                with self.assertRaisesRegex(ValueError, "incomplete original"):
                    list(hardware.selected(folder, platform, 8))
            path = folder / "preparation.json"
            bad = dict(build="v1", platform=platform, errors={"forged": "missing"})
            path.write_text(json.dumps(bad))
            with self.assertRaisesRegex(ValueError, "preparation"):
                originals.available(folder, platform, "v1")

    def test_hosted_artifacts_check_language_identity_counts_and_refusals(self):
        import numeric_reference as reference
        for lang in feature_sources.LANGUAGES:
            targets = features.references(lang)
            refs = {f"{lang}/{name}": feature_sources.expected(lang, name) for name in targets}
            if lang == "cil":
                refs["cil/static-initialization"] = reference.CIL_INIT
            rejected = {key: why for key, _, why in reference.negatives(lang)}
            good = dict(language=lang, build="job", reference=refs, rejected=rejected)
            reference.validate(good, lang, "job")
            for bad in (dict(language="other"), dict(build="old"), dict(reference={}),
                        dict(rejected={"foreign": "refused"})):
                with self.assertRaises(ValueError):
                    reference.validate(dict(good, **bad), lang, "job")

    def test_portable_scalar_artifacts_recheck_the_original_source_module_and_abi(self):
        from llvmlite import binding as llvm
        program = {"python": {"divide": "def probe(x, y): return x / 2.0 + y"}}
        with tempfile.TemporaryDirectory() as work, mock.patch.object(features, "programs", return_value=program):
            base, src = Path(work), Path(work) / "prepared"
            (base / "sources").mkdir()
            (src / "sources").mkdir(parents=True)
            (src / "modules").mkdir()
            lang, test, function = next(features.fixtures(src / "sources", "python"))
            data = llvm.parse_assembly("define double @probe_python_divide(double %x, double %y) "
                                       "{ ret double %x }").as_bitcode()
            module = src / "modules/divide.bc"
            module.write_bytes(data)
            row = {"status": "exported", "proof": features.proof(lang, test, function[0], data)}
            report = {"python/divide": row}
            (src / "features.json").write_text(json.dumps(report))
            stamp = src / "prepared.json"
            stamp.write_text(json.dumps(features.inventory(src, lang, "job", report)))
            rows, probes = features.load_language(base, src, lang, "job")
            self.assertEqual(rows, report)
            self.assertEqual([p[0] for p in probes], ["probe_python_divide"])
            with self.assertRaisesRegex(ValueError, "stale"):
                features.load_language(base, src, lang, "other")
            module.write_bytes(b"broken")
            with self.assertRaisesRegex(ValueError, "stale"):
                features.load_language(base, src, lang, "job")
            module.write_bytes(llvm.parse_assembly("define i32 @probe_python_divide() { ret i32 1 }").as_bitcode())
            stamp.write_text(json.dumps(features.inventory(src, lang, "job", report)))
            with self.assertRaisesRegex(ValueError, "LLVM type"):
                features.load_language(base, src, lang, "job")

    def test_output_rejects_wrong_width_missing_return_and_forged_bytes(self):
        key, spec = next((k, v) for k, v in originals.selection("ds").items() if k.startswith("lines-cil-"))
        native = [dict(imp, unwind=False, declaration="void {}(int{}_t);".format(
                  imp["symbol"], imp["params"][0][1:])) for imp in output.imports(spec)]
        exports = [dict(item, params=[], result="void", requires=[output.IMPORTS[row["language"]]["symbol"]])
                   for item, (_, row) in zip(originals.entries(key, spec), output.records(key, spec), strict=True)]
        abi = dict(imports=[imp["symbol"] for imp in native], native=native, exports=exports, calling_convention="C")
        originals.validate_abi(key, spec, abi)
        with self.assertRaisesRegex(ValueError, "wrong output declaration"):
            originals.validate_abi(key, spec, dict(abi, native=[dict(native[0], declaration="void f(double);")]))
        with self.assertRaisesRegex(ValueError, "unexpected output export"):
            originals.validate_abi(key, spec, dict(abi, exports=[dict(exports[0], result="I32"), *exports[1:]]))
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            (folder / "inputs").mkdir()
            for item, (_, row) in zip(exports, output.records(key, spec), strict=True):
                path = folder / item["source"]
                if row["language"] == "cil":
                    path.write_bytes(b"fixture")
                    path = path.with_suffix(".cs")
                path.write_bytes(output.source(row["language"], row["test"]))
            stamp = originals.metadata(key, spec, "build", "hash", folder)
            (folder / exports[0]["source"]).write_bytes(b"different assembly")
            self.assertNotEqual(stamp, originals.metadata(key, spec, "build", "hash", folder))
            path.write_bytes(b"forged")
            with self.assertRaisesRegex(ValueError, "changed output source"):
                originals.metadata(key, spec, "build", "hash", folder)

    def test_original_guest_evidence_binds_build_source_and_raw_record(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            key, platform = "set-1", "gba"
            source = b"assert.sameValue(1,1);"
            spec = {"targets": [platform], "scripts": [
                dict(language="javascript", test="original.js", assertions=1,
                     sha256=suite_inventory.digest(source))]}
            mode = mock.patch.object(originals, "selection", return_value={key: spec})
            with mode:
                inputs = folder / "exports" / key
                (inputs / "inputs").mkdir(parents=True)
                exports = list(originals.entries(key, spec))
                rows = list(originals.rows(key, spec))
                for (name, _, _, _, _), item in zip(rows, exports[::2], strict=True):
                    data = source if name.startswith("original/") else originals.CONTROLS[name.split("/")[-1]][0].encode()
                    (inputs / item["source"]).write_bytes(data)
                (inputs / "driver.c").write_bytes(originals.driver(key, spec).encode())
                (inputs / "cases.bc").write_bytes(b"fixture")
                (inputs / "unsupported.json").write_bytes(b"[]\n")
                pin = suite_inventory.digest(b"fixture")
                stamp = originals.metadata(key, spec, "build", pin)
                (inputs / "origin.json").write_text(json.dumps(stamp))
                imports = [originals.IMPORT["symbol"]]
                abi = dict(imports=imports, native=[dict(binding="assert.sameValue", unwind=False,
                               symbol=imports[0], declaration=originals.DECLARATION, ownership="borrowed",
                               callback=False, may_poll=False)],
                           calling_convention="C", exports=[dict(e, params=[], result="F64", requires=imports)
                                                         for e in exports])
                (inputs / "cases.bc.json").write_text(json.dumps(abi))
                names = [name for name, *_ in rows]
                reference = {name: {mode: [count, expected] for mode in originals.MODES}
                             for name, _, _, count, expected in rows}
                (inputs / "hosted.json").write_text(json.dumps(reference))
                cases.write_manifest(inputs, names, originals.INPUTS, checks=10)
                batch, extras = results.expected(inputs)
                target = folder / "tests" / platform
                target.mkdir(parents=True)
                # A single surviving image has no batch index.
                with self.assertRaisesRegex(ValueError, "missing image index"):
                    results.image_plan(folder, [(batch, extras)] * 2)
                manifest = dict(version=1, id="12345678", platform=platform, batch=batch,
                                cases=results.probes(platform) + names)
                image = target / "test.gba"
                image.write_bytes(b"image")
                results.save(image, manifest)
                n = len(manifest["cases"])
                result = results.validate(record(n, (1 << n) - 1), manifest)
                run = dict(result, id=manifest["id"], batch=batch, sha256=manifest["sha256"])
                path = folder / "reports/summary.json"
                path.parent.mkdir()
                path.write_text(json.dumps({"runs": {platform: run}}))
                proof = originals.evidence(folder, platform, "build")
                self.assertIs(proof["javascript", "test262", "original.js"]["passed"], True)
                index = folder / "tests/index.json"
                index.write_text("[]")
                with self.assertRaisesRegex(ValueError, "incomplete"):
                    originals.evidence(folder, platform, "build")
                index.unlink()
                with self.assertRaisesRegex(ValueError, "stale"):
                    originals.evidence(folder, platform, "other")
                with self.assertRaisesRegex(ValueError, "unexpected export"):
                    originals.validate_abi(key, spec, dict(abi, exports=list(reversed(abi["exports"]))))
                run["cases"][names[-1]] = 1
                path.write_text(json.dumps({"runs": {platform: run}}))
                with self.assertRaisesRegex(ValueError, "linked image"):
                    originals.evidence(folder, platform, "build")
                (inputs / exports[-1]["source"]).write_bytes(b"replacement")
                with self.assertRaisesRegex(ValueError, "pinned script"):
                    originals.evidence(folder, platform, "build")

    def test_claimed_pass_without_image_is_invalid(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            dest = folder / "emulator-ds/conformance"
            dest.mkdir(parents=True)
            test = next(iter(feature_sources.PLANS["javascript"]["suites"]["test262"]["required"]))
            row = dict(language="javascript", suite="test262", test=test, pin="p",
                       status="passed", image_sha256="0" * 64)
            data = dict(build="build", platform="ds", tests=[row])
            (dest / "results.json").write_text(json.dumps(data))
            with self.assertRaisesRegex(ValueError, "guest evidence"):
                conformance.reference_results(folder, "build", {"test262": {"sha256": "p"}})

    def test_platform_verdicts_are_unique_booleans(self):
        with tempfile.TemporaryDirectory() as work:
            base = Path(work)
            report = base / "reports/summary.json"
            report.parent.mkdir()
            verdict = {"cases": {"cil/loop": True}}
            for invalid in [{"gc": verdict}, {"ds": {"cases": {"cil/loop": "false"}}},
                            {"batch-1/ds": verdict, "batch-2/ds": verdict}]:
                report.write_text(json.dumps({"runs": invalid}))
                with self.assertRaises(ValueError):
                    list(feature_report.runs(base, "ds"))

    def test_workflow_baseline_suites_match_the_cli(self):
        import re
        workflow = (HERE.parent.parent / ".github/workflows/consoles.yml").read_text(encoding="utf-8")
        suites = {name for group in re.findall(r"\bsuites\+?=\(([\w ]+)\)", workflow)
                  for name in group.split()}
        self.assertIn("suspension", suites)
        self.assertIn("conformance", suites)
        self.assertEqual(suites, set(baseline.SUITES))


class HardwareTest(unittest.TestCase):
    """Use synthetic images only inside a temporary directory."""

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def preflight(self, platform="gc", negative=False, fail=False):
        base = self.root / ("emulator-" + platform) / "interop"
        names = results.probes(platform) + hardware.CHECKS
        manifest = dict(version=1, id="12345678", platform=platform, cases=names, device=True,
                        batch=dict(results.gc_batch(), suite_id="a" * 64, checks=len(hardware.CHECKS)))
        if negative:
            manifest["negative_control"] = True
        folder = base / "tests" / platform
        folder.mkdir(parents=True)
        for file in ("lumen.elf", "lumen.map", "sdk-compiler.txt"):
            (folder / file).write_text(file, encoding="utf-8")
        image = folder / console_targets.CATALOG[platform]["image"]
        image.write_bytes(b"fixture")
        results.save(image, manifest)
        data = record(len(names), (1 << len(names)) - 1 - int(fail), int(fail))
        run = dict(results.validate(data, manifest), id=manifest["id"],
                   batch=manifest["batch"], sha256=manifest["sha256"])
        (base / "reports").mkdir()
        hardware.write(base / "reports/summary.json", {"runs": {platform: run}})
        return data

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
        data = self.preflight(platform)
        dest = self.root / ("device-" + platform)
        plan = hardware.pack(self.root / ("emulator-" + platform), dest, platform, 3, "job")
        report = hardware.template(plan)
        report.update(model="test", loader="text", sdk="mock", ticks_per_second=1000000,
                      captured_at="2026-01-01T10:00:00+01:00", physical_device=True)
        run = report["runs"]["interop/" + platform]
        run.update(evidence="capture.log", lines=self.metrics(platform))
        (dest / "evidence").mkdir()
        (dest / "evidence/capture.log").write_text(
            "LUMEN1:" + data.hex() + "\n" + "\n".join(run["lines"]), encoding="ascii")
        return dest, report, run, data

    def test_require_physical_evidence_and_all_families(self):
        dest, report, _, _ = self.prepared("ds")
        entry = hardware.collect(self.root, "job", 3)
        self.assertEqual(entry["platforms"]["ds"]["status"], "Emulator only")
        self.assertFalse(entry["complete"])
        self.assertFalse((dest / "capture.json").exists())
        hardware.write(dest / "capture.json", suite_inventory.read(dest / "capture.template.json"))
        self.assertTrue(hardware.collect(self.root, "job", 3)["errors"])
        hardware.write(dest / "capture.json", report)
        for platform in ("wii", "n64", "md"):
            self.assertFalse(hardware.collect(self.root, "job", 3)["complete"])
            dest, report, _, _ = self.prepared(platform)
            hardware.write(dest / "capture.json", report)
        complete = hardware.collect(self.root, "job", 3)
        self.assertTrue(complete["complete"])
        self.assertIn("20.000", hardware.render(complete))
        later = hardware.collect(self.root, "job")
        self.assertEqual(later["platforms"]["md"]["status"], "Through phase 3")
        self.assertFalse(later["complete"])

    def test_copy_declines_fault_and_failed_preflight(self):
        for platform, negative in (("md", True), ("gc", False)):
            self.preflight(platform, negative, not negative)
            with self.assertRaises(ValueError):
                hardware.pack(self.root / ("emulator-" + platform), self.root / platform, platform, 3, "job")

    def test_capture_tied_to_exact_images_and_build(self):
        dest, report, run, _ = self.prepared()
        hardware.write(dest / "capture.json", report)
        self.assertEqual(hardware.inspect(dest, "gc", "job")["total"], 18)
        with self.assertRaises(ValueError):
            hardware.inspect(dest, "gc", "old")
        for changed in (dict(ticks_per_second=True), dict(model=" "), dict(captured_at="2026-01-01"),
                        dict(physical_device=False), dict(runs={}), dict(phase=4)):
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                hardware.write(dest / "capture.json", {**report, **changed})
                hardware.inspect(dest, "gc", "job")
        for changed in (dict(sha256="b" * 64), dict(evidence="../plan.json"), dict(lines=self.metrics(probe=8))):
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                runs = {"interop/gc": {**run, **changed}}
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
        self.assertEqual(hardware.inspect(dest, "gc", "job")["passed"], 18)
        grid(record(18, (1 << 18) - 2, 1)).save(path)
        status = hardware.collect(self.root, "job", 3)
        self.assertTrue(status["errors"])
        self.assertEqual(status["platforms"]["gc"]["status"], "Failed")
        grid(record()).save(path)
        self.assertTrue(hardware.collect(self.root, "job")["errors"])

    def test_emulator_report_must_come_from_same_run(self):
        dest, report, _, _ = self.prepared()
        hardware.write(dest / "capture.json", report)
        path = self.root / "emulator-gc/interop/reports/summary.json"
        emulator = suite_inventory.read(path)
        emulator["runs"]["gc"]["id"] = "99999999"
        hardware.write(path, emulator)
        invalid = hardware.collect(self.root, "job", 3)
        self.assertIn("different image", invalid["platforms"]["gc"]["error"])
        path.write_text("{}", encoding="ascii")
        (dest / "capture.json").unlink()
        missing = hardware.collect(self.root, "job", 3)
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


class BaselineTest(unittest.TestCase):
    def test_inventory_requires_guest_evidence_for_every_export(self):
        names = {f"{language}/{feature}" for language in feature_sources.LANGUAGES
                 for feature in features.required(language)}
        self.assertEqual(sum(len(features.original(l)) for l in feature_sources.LANGUAGES), 37)
        self.assertEqual(sum(len(features.candidates(l)) for l in feature_sources.LANGUAGES), 48)
        self.assertEqual(len(names), 85)
        outcomes = {name: {"status": "exported"} for name in names}
        linked = {"ds": {"cases": dict.fromkeys(names, True)}}
        self.assertEqual(baseline.inventory(outcomes, linked)["required"], sorted(names))
        missing = "cil/vector"
        del linked["ds"]["cases"][missing]
        with self.assertRaisesRegex(ValueError, "guest cases"):
            baseline.inventory(outcomes, linked)
        del outcomes[missing]
        with self.assertRaisesRegex(ValueError, "lost baseline"):
            baseline.inventory(outcomes, linked)

    def test_call_inventory_needs_controls_in_the_linked_image(self):
        names = {f"{lang}/{name}" for lang, probes in feature_sources.CALLS.items() for name in probes}
        outcomes = {name: {"status": "exported"} for name in names}
        linked = {"ds": {"cases": dict.fromkeys(names | {"calls/" + c for c in calls.CHECKS}, True)}}
        self.assertEqual(baseline.inventory(outcomes, linked, "calls")["required"], sorted(names))
        del linked["ds"]["cases"]["calls/closure-throw"]
        with self.assertRaisesRegex(ValueError, "guest cases"):
            baseline.inventory(outcomes, linked, "calls")

    def test_measurement_detects_a_changed_scalar_control(self):
        report = {"schema": baseline.SCHEMA, "platform": "ds", "cpu_model": {"target": "arm"},
                  "inventory": {"direct_scalar": {"bytes": 12, "sha256": "a"}}, "images": {}}
        changed = json.loads(json.dumps(report))
        changed["inventory"]["direct_scalar"]["sha256"] = "b"
        self.assertIn("inventory", baseline.compare(changed, report))

    def test_compare_ignores_run_ids_but_checks_memory_and_target(self):
        report = {"schema": baseline.SCHEMA, "platform": "ds", "cpu_model": {"target": "arm"},
                  "inventory": {}, "images": {"features": {"ds": {"sizes": {"text": 12}}}}}
        other = json.loads(json.dumps(report))
        other["images"]["features"]["ds"]["image_sha256"] = "different"
        self.assertFalse(baseline.compare(report, other))
        other["images"]["features"]["ds"]["sizes"]["text"] += 1
        self.assertIn("features", baseline.compare(report, other))
        other["platform"] = "wii"
        with self.assertRaisesRegex(ValueError, "different targets"):
            baseline.compare(report, other)


class ManagedTest(unittest.TestCase):
    def test_managed_artifacts_bind_build_source_controls_and_native_signature(self):
        from llvmlite import binding as llvm
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            sources = folder / "sources"
            sources.mkdir()
            list(features.fixtures(sources, "python"))
            suite = managed_inputs.Suite("storage", {"python": ["arrays"]}, (), storage)
            job, = suite.probes("python")
            code = folder / (job.symbol + ".bc")
            abi = folder / (job.symbol + ".bc.json")
            good = f"define i32 @{job.symbol}(ptr %ctx, double %x, double %y, ptr %out) {{ ret i32 0 }}"
            code.write_bytes(llvm.parse_assembly(good).as_bitcode())
            imports = sorted(storage.COMMON | {"lumen_v1_" + x for x in storage.SERVICES["array"]})
            entry = dict(symbol=job.symbol, params=["LumenContext*", "F64", "F64", "F64*"],
                         result="I32", requires=imports)
            abi.write_text(json.dumps(dict(exports=[entry], imports=imports)), encoding="utf-8")
            (folder / "negative.txt").write_text("expected refusal", encoding="utf-8")
            with mock.patch.object(managed, "header", return_value="verified"):
                row, _, _ = job.verify(folder, sources)
                rows = {job.label: row}
                (folder / "features.json").write_text(json.dumps(rows), encoding="utf-8")
                stamp = managed_inputs.inventory(folder, suite, "python", "v1", rows, None)
                (folder / "prepared.json").write_text(json.dumps(stamp), encoding="utf-8")
                actual, accepted, error = managed_inputs.load(folder, sources, suite, "python", "v1")
                self.assertEqual(actual, rows)
                self.assertIsNone(error)
                self.assertEqual([p.label for p, _, _ in accepted], ["python/arrays"])
                with self.assertRaisesRegex(ValueError, "stale"):
                    managed_inputs.load(folder, sources, suite, "python", "v2")
                for path in (code, abi, folder / "negative.txt", sources / "arrays.py"):
                    original = path.read_bytes()
                    path.write_bytes(original + b" ")
                    with self.assertRaisesRegex(ValueError, "stale"):
                        managed_inputs.load(folder, sources, suite, "python", "v1")
                    path.write_bytes(original)
                code.write_bytes(llvm.parse_assembly(good.replace("ptr %out", "i64 %out")).as_bitcode())
                with self.assertRaisesRegex(ValueError, "LLVM type"):
                    job.verify(folder, sources)

    def test_managed_partial_results_stay_with_their_language(self):
        suite = managed_inputs.Suite("storage", {"lua": ["arrays"], "python": ["arrays"]}, (), storage)
        job, = suite.probes("lua")
        def load(folder, sources, actual, language, build):
            if language == "python":
                raise ValueError("foreign build")
            return {job.label: {"status": "exported"}}, [(job, "", None)], None

        with tempfile.TemporaryDirectory() as work, mock.patch.object(managed_inputs, "load", side_effect=load):
            folder = Path(work)
            report, programs, complete, extra = managed_inputs.collect(
                folder, suite, lumen=None, sources=None, prepared=folder, build="v1")
            self.assertFalse(complete)
            self.assertIsNone(extra)
            self.assertEqual(report["lua/arrays"]["status"], "exported")
            self.assertEqual(report["python/arrays"]["status"], "error")
            self.assertEqual([p.label for p, _, _ in programs], ["lua/arrays"])
            self.assertEqual(suite_inventory.read(folder / "errors.json"), {"python": "foreign build"})

    def test_invalid_call_controls_do_not_hide_individual_exports(self):
        suite = storage.profile(calls=True)
        def load(folder, sources, actual, language, build):
            jobs = list(actual.probes(language))
            return {job.label: {"status": "exported"} for job in jobs}, [(j, "", None) for j in jobs], None

        with tempfile.TemporaryDirectory() as work, mock.patch.object(managed_inputs, "load", side_effect=load), \
                mock.patch.object(suite.adapter, "controls", side_effect=ValueError("wrong signature")):
            folder = Path(work)
            report, programs, complete, extra = managed_inputs.collect(
                folder, suite, lumen=None, sources=None, prepared=folder, build="v1")
            self.assertFalse(complete)
            self.assertIsNone(extra)
            self.assertEqual(len(programs), len(report))
            self.assertEqual(suite_inventory.read(folder / "errors.json"), {"javascript": "wrong signature"})

    def test_managed_batches_run_cross_language_controls_once(self):
        jobs = list(range(122))
        checks = storage.CONTROLS
        parts = list(storage.chunks(jobs, checks))
        self.assertEqual([n for part in parts for n in part], jobs)
        self.assertEqual(len(parts[0]) + len(checks), 60)
        self.assertEqual(len(parts[1]), 60)
        self.assertFalse(list(storage.chunks([], checks)))
        with self.assertRaisesRegex(ValueError, "too many controls"):
            list(storage.chunks(jobs, range(60)))

    def test_hardware_rejects_partial_or_repeated_managed_reports(self):
        for suite in ("storage", "calls", "suspension", "features"):
            programs, controls = baseline.assigned(suite)
            plan = sorted(programs) + sorted(controls)
            hardware.require_assignments(suite, plan)
            for bad in (plan[:-1], plan + plan[:1]):
                with self.assertRaisesRegex(ValueError, "hardware preflight"):
                    hardware.require_assignments(suite, bad)

    def test_managed_language_plans_do_not_relabel_programs(self):
        seen = set()
        for suite in (storage.profile(), storage.profile(calls=True), storage.profile(resume=suspension)):
            labels, controls = baseline.assigned(suite.name)
            jobs = [job for lang in suite.tests for job in suite.probes(lang)]
            self.assertEqual({job.label for job in jobs}, labels)
            self.assertEqual(len(jobs), len(labels))
            self.assertEqual(controls, {suite.name + "/" + test for test in suite.checks})
            self.assertTrue(seen.isdisjoint(labels))
            seen.update(labels)

    def test_services_are_additive_and_opt_in(self):
        parser = argparse.ArgumentParser()
        console_targets.service_options(parser)
        self.assertEqual(parser.parse_args([]).services, [])
        self.assertEqual(parser.parse_args(["--calls"]).services, ["calls"])
        self.assertEqual(parser.parse_args(["--suspension"]).services, ["suspension"])
        self.assertEqual(parser.parse_args(["--storage", "--calls"]).services, ["storage", "calls"])
        self.assertEqual(parser.parse_args(["--number-map"]).services, ["number-map"])
        self.assertEqual(parser.parse_args(["--array-sum"]).services, ["array-sum"])
        for lang, names in feature_sources.CALLS.items():
            self.assertTrue({calls.service(lang, name) for name in names} <= calls.KINDS.keys())
            self.assertTrue(set(names).isdisjoint(feature_sources.STORAGE[lang]))
            for name in names:
                self.assertEqual(len(feature_sources.expected(lang, name)), len(feature_sources.INPUTS))

    def test_minimal_symbol_audit_catches_private_frame_driver(self):
        from negative_control import optional_symbol
        self.assertTrue(optional_symbol("_RNvNtNtCs6MrF1okJZg5_8lumen_vm7managed6resume5drive"))
        self.assertTrue(optional_symbol("_ZN8lumen_vm7managed6resume10last_owner17h1234567890abcdefE"))
        self.assertTrue(optional_symbol("lumen_v1_catch_f64"))
        self.assertTrue(optional_symbol("_ZN8lumen_vm8bytecode8portable7package6Module6decodeE"))
        self.assertTrue(optional_symbol("lumen_packet_probe"))
        self.assertFalse(optional_symbol("_ZN8lumen_vm7managed6record5driveE"))

    def test_suspension_requires_all_language_probes_and_controls(self):
        names = {language + "/" + key for language, tests in suspension.PROBES.items() for key in tests}
        controls = {"suspension/" + key for key in suspension.CHECKS}
        for platform in cases.TARGETS:
            self.assertLessEqual(len(names | controls) + len(results.probes(platform)), 64)
        self.assertEqual(set(suspension.PROBES), set(feature_sources.LANGUAGES) - {"pascal"})
        outcomes = dict.fromkeys(names, {"status": "exported"})
        linked = {"ds": {"cases": dict.fromkeys(names | controls, True)}}
        self.assertEqual(baseline.inventory(outcomes, linked, "suspension")["required"], sorted(names))
        del linked["ds"]["cases"]["suspension/early-close"]
        with self.assertRaisesRegex(ValueError, "inventory"):
            baseline.inventory(outcomes, linked, "suspension")

    def test_suspension_contract_checks_owner_and_awaitable(self):
        imports = ["lumen_v1_" + s for s in ("frame_new", "frame_bank", "record_get_f64", "record_set_f64",
                                             "borrow_slot", "release", "throw_f64", "suspend")]
        entry = dict(symbol="probe", requires=imports, params=["LumenContext*", "F64", "LumenHandle**"],
                     result="I32", max_generated_frames=2, resume="promise", awaitable=0)
        report = dict(exports=[entry], imports=imports)
        with mock.patch.object(managed, "header", return_value="verified"):
            self.assertEqual(suspension.contract(report, "probe", "promise", "awaitable"), "verified")
            for key, wrong in (("awaitable", None), ("params", ["LumenContext*", "F64", "F64*"])):
                report["exports"] = [{**entry, key: wrong}]
                with self.assertRaisesRegex(ValueError, "suspension ABI"):
                    suspension.contract(report, "probe", "promise", "awaitable")

    def test_call_contract_rejects_an_unrelated_service(self):
        symbols, _ = calls.KINDS["exceptions"]
        imports = ["lumen_v1_" + s for s in symbols]
        entry = dict(symbol="probe", requires=imports, params=["LumenContext*", "F64", "F64", "F64*"], result="I32")
        report = dict(exports=[entry], imports=imports)
        with mock.patch.object(managed, "header", return_value="verified"):
            self.assertEqual(calls.contract(report, "probe", "exceptions"), "verified")
            imports.append("lumen_v1_bind")
            with self.assertRaisesRegex(ValueError, "call ABI"):
                calls.contract(report, "probe", "exceptions")

    def test_call_results_cannot_be_credited_to_storage(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for path in ("features", "calls/exports", "calls/reports", "storage/exports", "storage/reports"):
                (root / path).mkdir(parents=True)
            test = "javascript/closure"
            (root / "features/features.json").write_text(json.dumps({test: {"status": "unsupported"}}))
            accepted = json.dumps({test: {"status": "exported"}})
            (root / "calls/exports/features.json").write_text(accepted)
            passed = json.dumps({"runs": {"ds": {"cases": {test: True}}}})
            (root / "storage/reports/summary.json").write_text(passed)

            def row():
                text = feature_report.render({"ds": (root / "consoles", root / "features")}, matrix.LANGUAGES)
                return next(line for line in text.splitlines() if "JavaScript / closure" in line)
            self.assertIn("—", row())
            (root / "calls/reports/summary.json").write_text(passed)
            self.assertIn("| M |", row())
            (root / "storage/exports/features.json").write_text(accepted)
            with self.assertRaisesRegex(ValueError, "duplicate"):
                row()

    def test_suspension_matrix_keeps_missing_and_failed_separate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for phase in ("ds", "gc", "md"):
                base = root / phase / "suspension"
                (base / "exports").mkdir(parents=True)
                (base / "reports").mkdir()
                (base / "exports/features.json").write_text(json.dumps({"python/await": {"status": "exported"}}))
                if phase != "gc":
                    (base / "reports/summary.json").write_text(json.dumps(
                        {"runs": {phase: {"cases": {"python/await": phase == "ds"}}}}))
            jobs = {p: (root / p / "consoles", root / p / "features") for p in ("ds", "gc", "md")}
            text = feature_report.render(jobs, matrix.LANGUAGES)
            self.assertIn("| Python / await | M | — | **FAIL** |", text)

    def test_diagnostic_batch_reports_all_bad_rejections(self):
        with mock.patch.object(managed, "compile_program", side_effect=[ValueError("one"), None, ValueError("two")]) as run:
            with self.assertRaisesRegex(ValueError, "one\\ntwo"):
                managed.rejection_group(None, None, None, None, [("a", ""), ("b", ""), ("c", "")], [])
            self.assertEqual(run.call_count, 3)


    def test_error_carrier_and_constructor_are_part_of_the_abi(self):
        for language in ("javascript", "typescript", "lua", "luau", "python", "pascal", "cil"):
            self.assertIn("exceptions", feature_sources.CALLS[language])
            imports, services = calls.KINDS[calls.service(language, "exceptions")]
            self.assertIn("aot-exception", services)
            if language in ("javascript", "typescript"):
                self.assertEqual(imports, {"throw_f64", "catch_f64", "poll"})
            else:
                self.assertTrue({"throw_ref", "catch_ref", "release"} <= imports)
                self.assertIn("record_new" if language in ("cil", "python") else "string_new", imports)

    def test_dispatch_preserves_argument_order_and_capture_requirements(self):
        for language in ("javascript", "typescript", "lua", "luau", "python", "cil"):
            self.assertTrue({"dispatch", "dispatch_difference"} <= set(feature_sources.CALLS[language]))
            if language != "cil":
                variants = feature_sources.programs()[language]
                self.assertNotEqual(variants["dispatch"], variants["dispatch_difference"])
            self.assertEqual(feature_sources.expected(language, "dispatch_difference"),
                             [x - y for x, y in feature_sources.INPUTS])
            imports, _ = calls.KINDS[calls.service(language, "dispatch")]
            self.assertEqual("record_new" in imports, language in ("lua", "luau"))
        for language in ("javascript", "typescript", "cil"):
            self.assertEqual(storage.service(language, "allocation"), "record")

    def test_storage_uses_the_same_oracle_in_every_language(self):
        suites = feature_sources.STORAGE
        self.assertEqual(set(suites), set(feature_sources.LANGUAGES))
        for lang, probes in suites.items():
            self.assertIn("arrays", probes)
            for name in probes:
                self.assertIn(storage.service(lang, name), storage.SERVICES)
                self.assertEqual(len(feature_sources.expected(lang, name)), len(feature_sources.INPUTS))
        self.assertEqual(storage.service("cil", "allocation"), "record")
        self.assertEqual(storage.service("lua", "allocation"), "table")
        self.assertEqual(storage.service("javascript", "strings"), "string")

    def test_closed_lists_separate_storage_from_ordered_reduction(self):
        for case in ("list_window", "list_sum", "list_order"):
            self.assertIn(case, feature_sources.STORAGE["cil"])
            self.assertIn(case, features.references("cil"))
            self.assertNotIn(case, features.required("cil"))
            kind = storage.service("cil", case)
            self.assertEqual("array_sum_f64" in storage.SERVICES[kind], case != "list_window")
        inputs = feature_sources.INPUTS
        self.assertEqual(feature_sources.EXPECTED["list_window"], [21 + y - x for x, y in inputs])
        self.assertEqual(feature_sources.EXPECTED["list_sum"], [3*x + y for x, y in inputs])
        self.assertEqual(feature_sources.EXPECTED["list_order"], [(1e20 + x) - 1e20 + y for x, y in inputs])

    def test_numeric_collections_require_exact_methods_and_keys(self):
        for lang in ("javascript", "typescript", "cil"):
            probes = set(feature_sources.STORAGE[lang])
            self.assertTrue({"number_map", "number_has"} <= probes)
            self.assertEqual("number_set" in probes, lang != "cil")
            for name in probes & storage.NUMBER_KEYS.keys():
                self.assertEqual(storage.service(lang, name), name)
                self.assertIn(name, features.references(lang))
                self.assertNotIn(name, features.required(lang))
        self.assertIn("number_map_has", storage.SERVICES["number_has"])
        self.assertNotIn("number_map_get", storage.SERVICES["number_set"])
        for x, y in feature_sources.INPUTS:
            self.assertNotEqual(x, y)
        self.assertEqual(feature_sources.EXPECTED["number_map"],
                         [x - y + 2*x + 2 for x, y in feature_sources.INPUTS])
        self.assertEqual(feature_sources.EXPECTED["number_has"],
                         [5 if y in {0, x} else 2 for x, y in feature_sources.INPUTS])
        self.assertEqual(feature_sources.EXPECTED["number_set"],
                         [len({x, y, 0}) + 1 for x, y in feature_sources.INPUTS])

    def test_unicode_vectors_observe_each_language_unit_and_empty_strings(self):
        for language, first in zip(("javascript", "typescript", "lua", "luau", "python",
                                    "gdscript", "pascal", "cil"), (3, 3, 6, 6, 2, 2, 3, 4), strict=True):
            self.assertEqual(feature_sources.expected(language, "unicode"), [first, 0, 0, first])
            self.assertIn("unicode", feature_sources.STORAGE[language])
            self.assertEqual(storage.service(language, "unicode"), "string")
        self.assertIn("generic_type", features.required("cil"))

    def test_shared_string_graph_excludes_hosted_features(self):
        tree = ("lumen-vm v0.1.3|alloc,portable-string\n"
                "lumen-common v0.1.3|alloc,portable-hash,portable-text")
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(profiles, "run") as tool:
            tool.return_value = tree
            profiles.dependencies(Path(tmp), ("portable-string",), {})
            for flag in ("hosted", "font", "mem-stats"):
                tool.return_value = tree + "," + flag
                with self.assertRaisesRegex(ValueError, "unrelated common"):
                    profiles.dependencies(Path(tmp), ("portable-string",), {})

    def test_storage_verdict_requires_matching_native_and_guest_evidence(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for path in ("features", "storage/exports", "storage/reports"):
                (root / path).mkdir(parents=True)
            test = "cil/arrays"
            exports = {test: {"status": "unsupported", "reason": "requires managed storage"}}
            (root / "features/features.json").write_text(json.dumps(exports))
            (root / "storage/exports/features.json").write_text(json.dumps({test: {"status": "exported"}}))
            def row():
                text = feature_report.render({"ds": (root / "consoles", root / "features")}, matrix.LANGUAGES)
                return next(line for line in text.splitlines() if "C# (CIL) / arrays" in line)
            self.assertIn("—", row())
            for verdict in (False, True):
                data = {"runs": {"ds": {"cases": {test: verdict}}}}
                (root / "storage/reports/summary.json").write_text(json.dumps(data))
                self.assertIn("| M |" if verdict else "**FAIL**", row())
            exports[test]["status"] = "error"
            (root / "features/features.json").write_text(json.dumps(exports))
            self.assertIn("**ERR**", row())

    def test_service_requirements_are_exact_per_export(self):
        imports = managed.REQUIRED | {"lumen_v1_observe"}
        report = {"imports": sorted(imports), "exports": []}
        for name in ("array_sum", "array_observed", "array_indexed"):
            params = ["LumenContext*", "F64", "F64"]
            if name == "array_indexed":
                params.append("I32")
            required = imports if name == "array_observed" else managed.REQUIRED
            report["exports"].append(dict(symbol=name, requires=sorted(required),
                                          params=[*params, "F64*"], result="I32"))
        managed.validate(report)
        report["exports"][0]["requires"].append("lumen_v1_observe")
        with self.assertRaisesRegex(ValueError, "helper set"):
            managed.validate(report)
        report["exports"][0]["requires"].pop()
        report["exports"][2]["params"][0] = "I64"
        with self.assertRaisesRegex(ValueError, "incorrect managed ABI"):
            managed.validate(report)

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

    def test_cpu_measurements_do_not_imply_a_guest_pass(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            folder = root / "emulator-ds/managed"
            cpu = folder / "exports/size/ds"
            cpu.mkdir(parents=True)
            data = {"managed": {"peak_requested": 1024, "stack_touched": 120,
                                "oom_sites_verified": 6, "median_host_ns": 2000000},
                    "delta": {"text": 52}}
            (cpu / "measurement.json").write_text(json.dumps(data), encoding="utf-8")
            self.assertIn("| DS | size | — | +52 |", matrix.managed_results(root))
            (folder / "reports").mkdir()
            summary = {"runs": {"batch-2/ds": {"cases": {"gc/smoke": True,
                        "managed/size/sum": True, "managed/size/collection": False}}}}
            (folder / "reports/summary.json").write_text(json.dumps(summary), encoding="utf-8")
            self.assertIn("| DS | size | 1/2 |", matrix.managed_results(root))

    def test_reference_has_one_arrays_row(self):
        self.assertEqual(features.references("cil").count("arrays"), 1)
        self.assertEqual(len(set(managed.CHECKS)), 12)


class ProtocolTest(unittest.TestCase):
    def test_cil_inventory_comes_from_the_declared_signatures(self):
        probes = features.cil_probes()
        self.assertEqual(probes["vector"], "F32")
        self.assertEqual(probes["signed_shift"], "I32")
        self.assertEqual(probes["absolute"], "F64")
        self.assertNotIn("word_math", probes)
        self.assertNotIn("wrong_exception", probes)

    def test_feature_inventory_and_baselines(self):
        configured = {key for group in feature_report.GROUPS.values() for key in group}
        self.assertEqual(configured - {"managed-scene", "record-fields"}, set(feature_sources.EXPECTED))
        scripts = feature_sources.programs()
        self.assertEqual(set(scripts) | {"cil"}, set(feature_sources.LANGUAGES))
        for language, sources in scripts.items():
            self.assertTrue(features.BASELINE <= sources.keys())
            self.assertTrue(sources.keys() <= configured)
            for name in sources:
                self.assertEqual(len(feature_sources.INPUTS), len(feature_sources.expected(language, name)))
        reason = "cannot export probe: unsupported scalar branch Some(PushHandler) at pc 0"
        self.assertTrue(features.rejection("javascript", "exceptions", 1, reason))
        self.assertFalse(features.rejection("javascript", "loop", 1, reason))
        self.assertFalse(features.rejection("javascript", "exceptions", -11, reason))
        self.assertFalse(features.rejection("cil", "exceptions", 1, "cannot resolve type System.Exception"))
        self.assertFalse(features.rejection("cil", "vector", 1, "vector requires the runtime"))
        for language in feature_sources.LANGUAGES:
            for candidate in features.candidates(language):
                self.assertFalse(features.rejection(language, candidate, 1, "call needs managed storage"))

    def test_hosted_exported_scripts_have_explicit_module_kinds(self):
        import numeric_reference
        for lang, ext in feature_sources.LANGUAGES.items():
            actual = numeric_reference.hosted_extension(lang)
            self.assertEqual(actual, {"javascript": "mjs", "typescript": "mts"}.get(lang, ext))

    def test_feature_report_requires_a_guest_verdict(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out = root / "features"
            (out / "reports").mkdir(parents=True)
            exports = {"cil/loop": {"status": "exported"},
                       "cil/vector": {"status": "exported"},
                       "cil/absolute": {"status": "error", "reason": "compiler crash"},
                       "cil/closure": {"status": "unsupported", "reason": "needs <storage>"}}
            (out / "features.json").write_text(json.dumps(exports))
            runs = {"batch-1/ds": {"cases": {"cil/loop": False}}, "batch-2/ds": {"error": "timeout"}}
            (out / "reports/summary.json").write_text(json.dumps({"runs": runs}))
            report = feature_report.render({"ds": (root, out)}, matrix.LANGUAGES)
            self.assertIn("C# (CIL) / loop | **FAIL**", report)
            self.assertIn("C# (CIL) / vector | —", report)
            self.assertIn("C# (CIL) / absolute | **ERR**", report)
            self.assertIn("C# (CIL) / closure | U", report)
            self.assertIn("needs &lt;storage&gt;", report)
            self.assertIn("timeout", report)

    def test_artifact_matrix_keeps_jobs_separate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for platform in ("ds", "gba"):
                job = root / f"emulator-{platform}"
                reports = job / "consoles/reports"
                reports.mkdir(parents=True)
                ok = platform == "ds"
                run = {"cases": {"cil/move": ok}, "first_error": 0 if ok else 1}
                (reports / "summary.json").write_text(json.dumps({"runs": {platform: run}}))
                suite = "success" if ok else "failure"
                (job / "stages.txt").write_text(f"success {suite} success success")
            report = matrix.artifacts(root)
            self.assertIn("| Language suite | OK | **FAIL** | —", report)
            self.assertIn("| C# (CIL) | 1/1 | **FAIL 0/1** | —", report)
            self.assertIn("emulator-gba/consoles/gba: cil/move", report)

    def test_console_matrix(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp) / "consoles"
            game = Path(tmp) / "game"
            (base / "tests").mkdir(parents=True)
            (base / "reports").mkdir()
            (game / "reports").mkdir(parents=True)
            plan = [[{}, ["cil/score", "test262-numeric/a"]], [{}, ["test262-numeric/b", "lua/move"]]]
            (base / "tests/index.json").write_text(json.dumps(plan))
            first = {"cases": {"cil/score": False, "test262-numeric/a": True},
                     "first_error": 5, "batch": {"unsupported": {"syntax": 42}}}
            runs = {"batch-1/ds": first, "batch-1/gba": first,
                    "batch-2/ds": {"error": "timeout <boot>"},
                    "batch-2/gba": {"cases": {"test262-numeric/b": True, "lua/move": True}}}
            (base / "reports/summary.json").write_text(json.dumps({"runs": runs}))
            (game / "reports/summary.json").write_text(json.dumps({
                "runs": {"ds": {"cases": {"game/integration": True}}}}))
            report = matrix.render(base, game)
            self.assertIn("| C# (CIL) | **FAIL 0/1** |", report)
            self.assertIn("batch-1/ds: cil/score", report)
            self.assertIn("| Test262 (numeric) | 1/1 partial | 2/2 | —", report)
            self.assertIn("| Lua | ERR | 1/1 |", report)
            self.assertIn("| Mixed game | 1/1 | —", report)
            self.assertIn("timeout &lt;boot&gt;", report)
            self.assertIn("skipped 42 unsupported", report)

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
        console_targets.machine(llvm, target["triple"], target["cpu"], target["game_features"])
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

    @mock.patch("cases.compile_functions", return_value=mock.Mock(as_bitcode=lambda: b"BC"))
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
        self.assertEqual(set(cases.read_manifest(out / "library.json")["inputs"]), {"game.h", "game.bc"})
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
        self.assertEqual({p.path.suffix for p in found if p.language == "cil"}, {".cs"})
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
        self.assertEqual({p.origin for p in programs.select(items, origin="corpus")}, {"corpus"})
        self.assertEqual(len(programs.select(items, limit=2)), 4)
        self.assertEqual([p.name for p in programs.select(items, filters=["python/1", "luau/2"], origin="corpus")],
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
        self.assertLessEqual(len(programs.clip("x" * 500)), 80)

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
            R(P.SKIPPED, "no dotnet", groups=["text"], language="cil"),
        ]
        report = P.capabilities(results)
        self.assertEqual(report["python"]["text"]["status"], "general")
        self.assertEqual(report["python"]["suspension"]["status"], "unsupported")
        self.assertEqual(report["python"]["control"]["status"], "unverified")
        self.assertEqual(report["luau"]["collections"]["status"], "restricted")
        self.assertEqual(report["cil"]["text"]["status"], "unverified")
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

    def test_report_round_trips_through_the_conformance_reader(self):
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
        self.assertEqual(programs.compile_command("lumen", "a.py", "a.bc", "llvm-bc", console=True)[-4:],
                         ["--llvm-console", "portable", "--llvm-opt", "size"])


if __name__ == "__main__":
    unittest.main()
