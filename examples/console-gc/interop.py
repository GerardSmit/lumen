"""The boundary between generated code, C and a console SDK.

The generated module passes numbers and a borrowed byte range to C (interop/driver.c), which hands
the bytes to a function of the SDK. The driver also checks the initialization guards of the runtime.
"""
import argparse
from pathlib import Path
import shutil
import subprocess

import cases

HERE = Path(__file__).resolve().parent / "interop"
CHECKS = ["init/retry", "init/cyclic-read", "native/typed-f64", "native/utf8-bytes", "sdk/borrowed-bytes"]


def prepare(out, compiler, *, device=False):
    out.mkdir(parents=True, exist_ok=True)
    subprocess.run([compiler, out], check=True, timeout=60)
    shutil.copyfile(out / "interop.bc", out / "cases.bc")
    driver = (HERE / "driver.c").read_text(encoding="utf-8")
    if device:
        driver = "#define LUMEN_TEST_DEVICE 1\n" + driver
    (out / "driver.c").write_text(driver, encoding="utf-8")
    (out / "unsupported.json").write_text("[]\n", encoding="utf-8")
    cases.write_manifest(out, CHECKS, cases.INPUTS, checks=len(CHECKS), sdk_probe=True, device=device)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--compiler", type=Path, required=True, help="the console_contract example")
    parser.add_argument("--only", choices=cases.TARGETS, nargs="+", default=cases.TARGETS)
    parser.add_argument("--device", action="store_true", help="enable device clocks, stack and heap measurements")
    args = parser.parse_args()
    out = args.out.resolve()
    prepare(out, args.compiler.resolve(), device=args.device)
    for platform in args.only:
        cases.emit(out, platform)


if __name__ == "__main__":
    main()
