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


class Compare(unittest.TestCase):
    def parse(self, output, log=""):
        state = SimpleNamespace(stdout=output, stderr=log)
        with patch.dict(measure.__globals__, run=lambda *a, **k: state):
            return measure(["engine"], {}, ["loop"], {"loop": "17"})

    def test_incomplete_or_incorrect_run(self):
        for output in ["", "R loop 1 17\nR loop 2 17", "R extra 1 17", "R loop 1 16",
                       "R loop 1 17/18", "R loop 1 NaN", "R loop 1 Inf", "R loop -1 17",
                       "R loop nan 17", "R loop inf 17", "R loop 0 17"]:
            with self.subTest(output=output), self.assertRaises(ValueError):
                self.parse(output)
        self.assertEqual(self.parse("other\nR loop 1.5 17"), {"loop": 1.5})

    def test_a_timed_process_cannot_compile_at_runtime(self):
        with self.assertRaisesRegex(RuntimeError, "runtime compilation"):
            self.parse("R loop 1 17", "lumen-opt id=1 level=Balanced")

    def tools(self, commands, failing=""):
        def process(command, timeout, **_):
            commands.append(command)
            step = "compile" if command[0] == "lumen-cli" else "link"
            output = Path(command[command.index("-o") + 1])
            if step != failing:
                output.write_bytes(b"machine code")
            return SimpleNamespace(status=int(step == failing), stderr=f"runtime features: {step}")

        return SimpleNamespace(
            lumen="lumen-cli", timeouts={"compile": 1, "link": 1}, archive_for=lambda services: "runtime.a",
            link_command=lambda obj, exe, archive: ["clang", obj, archive, "-o", exe]), process

    def test_a_failed_build_stops_the_comparison(self):
        for step in ("compile", "link"):
            tools, process = self.tools([], step)
            with self.subTest(step=step), tempfile.TemporaryDirectory() as work:
                with patch.object(runner["programs"], "run_process", process), self.assertRaisesRegex(RuntimeError, step):
                    runner["build"](tools, Path(work) / "bench.js", Path(work), "speed")

    def test_best_time_per_case_and_gate(self):
        with tempfile.TemporaryDirectory() as work, redirect_stdout(io.StringIO()):
            path = Path(work) / "bench.js"
            report = Path(work) / "result.json"
            path.write_bytes(b"// fixed source")
            argv = ["compare-aot.py", str(path), "--qjs", "qjs", "--lumen", "lumen-cli", "--rounds", "2",
                    "--level", "size", "--output", str(report), "--require-faster"]
            timings = {"qjs": [(10, 40), (15, 20)], "interpreter": [(10, 10), (6, 12)],
                       "aot": [(11, 25), (10, 20)]}
            commands = []
            tools, process = self.tools(commands)

            def compile_or_link(command, timeout, **_):
                if command[0] == "lumen-cli":
                    self.assertEqual(Path(command[2]).read_bytes(), b"// fixed source")
                    path.write_bytes(b"// different source")
                return process(command, timeout)

            def run(command, **settings):
                engine = "aot" if len(command) == 1 else "interpreter" if settings else "qjs"
                if engine != "aot":
                    self.assertEqual(command[1].read_bytes(), b"// fixed source")
                if engine == "interpreter":
                    self.assertEqual((settings["LUMEN_NO_JIT"], settings["LUMEN_VM_JIT"]), ("1", "off"))
                    self.assertEqual(settings["LUMEN_OPT_STATS"], "1")
                a, b = timings[engine].pop(0)
                return SimpleNamespace(stdout=f"R loop {a} 2\nR calls {b} 7", stderr="")

            with patch.object(sys, "argv", argv), patch.object(runner["programs"], "run_process", compile_or_link), \
                    patch.dict(measure.__globals__, run=run, CASES=("loop", "calls"), toolchain=lambda *_: tools):
                with self.assertRaises(SystemExit):
                    runner["main"]()
            self.assertEqual(commands[0][-2:], ["--llvm-opt", "size"])
            data = json.loads(report.read_text(encoding="utf-8"))
            self.assertEqual(data["best_ms"]["qjs"], {"loop": 10, "calls": 20})
            self.assertEqual(data["executable_bytes"], len(b"machine code"))
            self.assertEqual(data["speedup_vs_qjs"]["aot"]["geomean"], 1)
            self.assertAlmostEqual(data["speedup_vs_qjs"]["interpreter"]["geomean"], (10 / 3) ** 0.5)


if __name__ == "__main__":
    unittest.main()
