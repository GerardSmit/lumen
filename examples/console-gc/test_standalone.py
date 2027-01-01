"""End-to-end tests for the standalone host and the compiler feature report."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from console_targets import runtime_features
from programs import compile_command
from standalone import standalone


@unittest.skipUnless(os.environ.get("LUMEN_CLI"), "set LUMEN_CLI to an LLVM compiler with JS")
class Standalone(unittest.TestCase):
    def test_runtime_manifest(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "game.js"
            src.write_text('console.log("hello")')
            report = src.with_suffix(".runtime.json")
            cmd = compile_command(os.environ["LUMEN_CLI"], src, src.with_suffix(".o"), "obj")
            subprocess.run(cmd, check=True)
            self.assertFalse(report.exists())
            for standalone in (False, True):
                args = ["--llvm-standalone"] if standalone else []
                subprocess.run([*cmd, "--llvm-runtime-manifest", *args], check=True)
                manifest = json.loads(report.read_bytes())
                if not standalone:
                    self.assertIsInstance(manifest.pop("image"), int)
                    self.assertNotIn(b"Cannot convert a BigInt", src.with_suffix(".o").read_bytes())
                self.assertEqual(manifest, {
                    "version": 1, "abi": "output" if standalone else "managed",
                    "intrinsics": [] if standalone else [1],
                    "features": [] if standalone else ["aot-dynamic-base", "aot-lib-output"],
                    "requirements": {"heap": not standalone, "gc": not standalone,
                                     "interpreter": False, "jit": False},
                })
            report.unlink()
            report.symlink_to(src)
            result = subprocess.run([*cmd, "--llvm-runtime-manifest"], capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertTrue(report.is_symlink())

    def test_per_function_selection(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "op.js"
            cmd = compile_command(os.environ["LUMEN_CLI"], src, src.with_suffix(".o"), "obj")
            for expression, expected in [("Math.sin(1)", [1]), ("Array.isArray('x')", [1]),
                                         ("Math.sin('1')", [1, 41]), ("Math.cos('1')", [1, 42]),
                                         ("Math.sin('1'), Math.cos('1'), Math.sin('2')", [1, 41, 42])]:
                with self.subTest(expression=expression):
                    src.write_text(f"console.log({expression})")
                    subprocess.run([*cmd, "--llvm-opt", "size", "--llvm-runtime-manifest"], check=True)
                    manifest = json.loads(src.with_suffix(".runtime.json").read_bytes())
                    self.assertEqual(manifest["intrinsics"], expected)

    def test_same_features_different_dispatchers(self):
        # Both modules request the same Cargo features. An archive reused
        # without tracking the operation IDs will reject the second call.
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "op.js"
            target = Path(os.environ.get("CARGO_TARGET_DIR", tmp))
            for operation, expected in [("sin", b"0\n"), ("cos", b"1\n")]:
                src.write_text(f"console.log(Math.{operation}('0'))")
                exe = Path(tmp) / operation
                standalone(os.environ["LUMEN_CLI"], src, exe, target, managed=True)
                self.assertEqual(subprocess.check_output([exe]), expected)

    def test_library_selection(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "app.js"
            for program, needed in [
                ('console.log("BigInt", "RegExp")', set()),
                ('console.log("sort", "valueOf", "then", "test", "match")', set()),
                ('console.log(17n)', {"aot-bigint"}),
                ('console.log(new RegExp("a").test("a"))', {"aot-regex"}),
                ('console.log(123456789012345678901234567890n)', {"aot-bigint"}),
                ('console.log(/x/.test("xyz"))', {"aot-regex"}),
                ("console.log(Math.sin('1'))", {"aot-lib-math"}),
                ('console.log([2, 1].sort())', {"aot-lib-sort"}),
            ]:
                with self.subTest(program=program):
                    src.write_text(program)
                    cmd = compile_command(os.environ["LUMEN_CLI"], src, src.with_suffix(".o"), "obj")
                    built = subprocess.run([*cmd, "--llvm-opt", "size"], check=True, capture_output=True, text=True)
                    features = set(runtime_features(built.stderr))
                    self.assertTrue(needed <= features, features)
                    if not needed:
                        self.assertEqual(features, {"aot-lib-output"})
                    else:
                        self.assertEqual(features & {"aot-regex", "aot-bigint", "aot-lib-sort", "aot-lib-math"}, needed)

    def test_named_and_escaping_globals(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "globals.js"
            cmd = compile_command(os.environ["LUMEN_CLI"], src, src.with_suffix(".o"), "obj")
            for program, needed in [
                ('globalThis.callback = x => x + 1', False),
                ('globalThis.callback = x => globalThis.JSON.stringify(x)', True),
                ('globalThis.callback = key => globalThis[key]', True),
            ]:
                with self.subTest(program=program):
                    src.write_text(program)
                    subprocess.run([*cmd, "--llvm-runtime-manifest"], check=True)
                    report = json.loads(src.with_suffix(".runtime.json").read_bytes())
                    self.assertEqual("aot-json" in report["features"], needed, report)

    def test_computed_and_reflected_members(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "dynamic.js"
            for program, needed in [
                ('function f(k) { return Math[k](2); } console.log(f("sin"))', "aot-lib-math"),
                ('console.log(globalThis["Reg" + "Exp"]("x").test("x"))', "aot-regex"),
            ]:
                with self.subTest(program=program):
                    src.write_text(program)
                    cmd = compile_command(os.environ["LUMEN_CLI"], src, src.with_suffix(".o"), "obj")
                    result = subprocess.run([*cmd, "--llvm-opt", "size", "--llvm-standalone"],
                                            check=True, capture_output=True, text=True)
                    self.assertIn("runtime ABI: managed", result.stderr)
                    self.assertIn(needed, runtime_features(result.stderr))

    def test_managed_text(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "managed.js"
            src.write_text('const s = "second line with a heap string"; console.log("a", "λ", s); console.warn(s)')
            exe = src.with_suffix("")
            target = Path(os.environ.get("CARGO_TARGET_DIR", tmp))
            standalone(os.environ["LUMEN_CLI"], src, exe, target, managed=True, strip=False)
            result = subprocess.run([exe], capture_output=True, check=True)
            self.assertEqual((result.stdout, result.stderr), ("a λ second line with a heap string\n".encode(), b"second line with a heap string\n"))
            symbols = subprocess.check_output(["nm", exe])
            for symbol in (b"lumen_v1_context_new", b"lumen_v1_module_run", b"lumen_v1_context_close", b"lumen_d1_load"):
                self.assertIn(symbol, symbols)
            for symbol in (b"lumen_host_write", b"lumen_v1_set_clock", b"lumen_v1_run_jobs", b"quick_intrinsic", b"library5lists4call",
                           b"library7objects4call", b"library7inspect", b"library4math4call", b"6t_find", b"8equality", b"9MadeNames3add", b"5AREAS"):
                self.assertFalse(symbol in symbols, symbol)

    def test_managed_image_specialization(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "image.js"
            target = Path(os.environ.get("CARGO_TARGET_DIR", tmp))
            exe = src.with_suffix("")
            # Same dispatcher, different string representations. Reusing an
            # archive compiled for the first image would reject the second.
            for message in ("a regular long string", "a reserved scalar \U0010f800"):
                src.write_text(f'console.log("{message}")')
                standalone(os.environ["LUMEN_CLI"], src, exe, target, managed=True)
                self.assertEqual(subprocess.check_output([exe]), (message + "\n").encode())

    def test_managed_clock(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "clock.luau"
            src.write_text("print(os.clock())")
            exe = src.with_suffix("")
            target = Path(os.environ.get("CARGO_TARGET_DIR", tmp))
            standalone(os.environ["LUMEN_CLI"], src, exe, target, managed=True, strip=False)
            self.assertGreater(float(subprocess.check_output([exe])), 0)
            symbols = subprocess.check_output(["nm", exe])
            self.assertTrue(b"lumen_v1_set_clock" in symbols)
            self.assertFalse(b"lumen_v1_run_jobs" in symbols)

    def test_managed_composition(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "mixed.js"
            src.write_text('console.log(/x/.test("xyz"), 9n + 4n, Math.sqrt(81));')
            exe = src.with_suffix("")
            standalone(os.environ["LUMEN_CLI"], src, exe, Path(os.environ.get("CARGO_TARGET_DIR", tmp)) / "mixed")
            self.assertEqual(subprocess.check_output([exe]), b"true 13n 9\n")

    def test_other_frontends(self):
        programs = {
            "ts": 'const message: string = "type"; console.info(message)',
            "luau": 'print("one", "two")',
            "py": 'print("three")',
            "gd": 'extends Node\nfunc main():\n    print("four")\n',
            "pas": "program Example; begin WriteLn('five'); end.",
        }
        with tempfile.TemporaryDirectory() as tmp:
            for ext, source in programs.items():
                with self.subTest(ext=ext):
                    src = Path(tmp) / ("sample." + ext)
                    src.write_text(source)
                    cmd = compile_command(os.environ["LUMEN_CLI"], src, src.with_suffix(".o"), "obj")
                    result = subprocess.run([*cmd, "--llvm-opt", "size", "--llvm-standalone"],
                                            check=True, capture_output=True, text=True)
                    self.assertIn("runtime ABI:", result.stderr)
                    managed = subprocess.run([*cmd, "--llvm-opt", "size"], check=True, capture_output=True, text=True)
                    services = set(runtime_features(managed.stderr))
                    self.assertIn("aot-lib-output", services)
                    self.assertEqual(services, {"aot-lib-output"})
                    if ext in ("ts", "luau"):
                        self.assertIn("runtime ABI: output", result.stderr)
                        self.assertFalse(runtime_features(result.stderr))

    def test_host_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "app.js"
            src.write_text('console.log("a", "b"); console.error("error"); console.log("c")')
            exe = src.with_suffix("")
            standalone(os.environ["LUMEN_CLI"], src, exe, Path(tmp) / "target")
            result = subprocess.run([exe], capture_output=True, check=True)
            self.assertEqual((result.stdout, result.stderr), (b"a b\nc\n", b"error\n"))
            self.assertNotIn(b"lumen_v1_module", subprocess.check_output(["nm", "-u", exe]))
            self.assertLess(exe.stat().st_size, 128 * 1024)


if __name__ == "__main__":
    unittest.main()
