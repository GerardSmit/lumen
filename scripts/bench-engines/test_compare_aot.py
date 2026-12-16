"""Run with python -B scripts/bench-engines/test_compare_aot.py."""
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import runpy
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

runner = runpy.run_path(str(Path(__file__).with_name("compare-aot.py")))
measure = runner["measure"]
native = "installed native image for 3 of 3 prototypes\nentering native image for f\n"


class Compare(unittest.TestCase):
    def parse(self, output, log=None):
        state = SimpleNamespace(stdout=output, stderr=log or "")
        env = {} if log is None else {"LUMEN_VM_JIT": "aot-only"}
        with patch.dict(measure.__globals__, run=lambda *a, **k: state):
            return measure([], env, ["loop"], {"loop": "17"}, [])

    def test_incomplete_or_incorrect_run(self):
        for output in ["", "R loop 1 17\nR loop 2 17", "R extra 1 17", "R loop 1 16",
                       "R loop 1 17/18", "R loop 1 NaN", "R loop 1 Inf", "R loop -1 17",
                       "R loop nan 17", "R loop inf 17", "R loop 0 17"]:
            with self.subTest(output=output), self.assertRaises(ValueError):
                self.parse(output)

    def test_installation_and_entry_are_both_required(self):
        for log in ["", native.splitlines()[0], native.splitlines()[1],
                    native + "native image not loaded", native.replace("3 of 3", "3 of 2")]:
            with self.subTest(log=log), self.assertRaises(RuntimeError):
                self.parse("R loop 1 17", log)

    def test_retiring_after_entry_is_not_native_coverage(self):
        with self.assertRaisesRegex(RuntimeError, "retired"):
            self.parse("R loop 1 17", native + "[vm-jit] retire f (deopts)\n")

    def test_neither_mode_can_compile_at_runtime(self):
        def run(command, **settings):
            self.assertEqual(settings["LUMEN_OPT_STATS"], "1")
            return SimpleNamespace(stdout="R loop 1 17", stderr=native + "lumen-opt id=1 level=Balanced")

        with patch.dict(measure.__globals__, run=run):
            for mode in ("off", "aot-only"):
                with self.subTest(mode=mode), self.assertRaisesRegex(RuntimeError, "runtime compilation"):
                    measure(["engine"], {"LUMEN_VM_JIT": mode}, ["loop"], {"loop": "17"}, [])

    def test_missing_entry_in_one_case_fails_even_if_the_suite_entered_native_code(self):
        def run(command, **settings):
            if command[1] == "compile":
                return
            case = command[2].stem
            log = native if case == "loop" else native.splitlines()[0]
            return SimpleNamespace(stdout=f"R {case} 1 17", stderr=log)

        with tempfile.TemporaryDirectory() as work, redirect_stdout(io.StringIO()):
            with patch.dict(measure.__globals__, run=run), self.assertRaisesRegex(RuntimeError, "calls:"):
                runner["verify_cases"](Path(work), "native", "speed", b"// source", {"loop": "17", "calls": "17"})

    def test_best_per_case_gate_and_native_evidence(self):
        with tempfile.TemporaryDirectory() as work, redirect_stdout(io.StringIO()):
            path = Path(work) / "bench.js"
            report = Path(work) / "result.json"
            path.write_bytes(b"// fixed source")
            argv = ["compare-aot.py", str(path), "--qjs", "qjs", "--rounds", "2",
                    "--output", str(report), "--require-faster"]
            timings = {"qjs": [(10, 40), (15, 20)], "interpreter": [(10, 10), (6, 12)],
                       "aot": [(11, 25), (10, 20)]}

            def run(command, **settings):
                if command[1] == "compile":
                    if command[2].stem == "bench":
                        self.assertEqual(command[2].read_bytes(), path.read_bytes())
                    else:
                        selected = f'var ONLY = "{command[2].stem}";\n// fixed source'.encode()
                        self.assertEqual(command[2].read_bytes(), selected)
                        self.assertTrue(all(not t for t in timings.values()))
                    command[3].write_bytes(b"test")
                    path.write_bytes(b"// different source")
                    return
                engine = "aot" if command[1] == "run" else "interpreter" if settings else "qjs"
                if engine != "aot":
                    self.assertEqual(command[1].read_bytes(), b"// fixed source")
                if engine == "interpreter":
                    self.assertEqual(settings["LUMEN_NO_JIT"], "1")
                    self.assertEqual(settings["LUMEN_VM_JIT"], "off")
                if engine == "aot":
                    self.assertEqual(settings["LUMEN_VM_JIT"], "aot-only")
                    if command[2].stem in ("loop", "calls"):
                        name = command[2].stem
                        value = 2 if name == "loop" else 7
                        return SimpleNamespace(stdout=f"R {name} 1000 {value}", stderr=native)
                a, b = timings[engine].pop(0)
                return SimpleNamespace(stdout=f"R loop {a} 2\nR calls {b} 7", stderr=native)

            with patch.object(sys, "argv", argv), patch.dict(measure.__globals__, run=run,
                                                             CASES=("loop", "calls")):
                with self.assertRaises(SystemExit):
                    runner["main"]()
            data = json.loads(report.read_text(encoding="utf-8"))
            self.assertEqual(data["best_ms"]["qjs"], {"loop": 10, "calls": 20})
            self.assertEqual(len(data["native_rounds"]), 2)
            self.assertEqual(list(data["isolated_native"]), ["loop", "calls"])
            self.assertEqual(data["isolated_native"]["calls"]["entered_from_vm"], 1)
            self.assertEqual(data["speedup_vs_qjs"]["aot"]["geomean"], 1)
            self.assertAlmostEqual(data["speedup_vs_qjs"]["interpreter"]["geomean"], (10 / 3) ** 0.5)


if __name__ == "__main__":
    unittest.main()
