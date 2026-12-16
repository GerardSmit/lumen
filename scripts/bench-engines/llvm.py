"""Compare warm LLVM loop times and IR sizes with and without TypeScript guards."""

import argparse
import os
from pathlib import Path
import statistics
import subprocess
import tempfile


def measure(cli, root, ext, count, runs):
    typed = ext == "ts"
    t = ": number" if typed else ""
    source = f"""function iterate(n{t}, x{t}, k{t}){t} {{
    for (let i = 0; i < n; ++i) x = x * k + 1.25;
    return x;
}}
for (let run = 0; run < {runs + 1}; run++) {{
    const start = Date.now();
    const result = iterate({count}, run + 0.25, 0.999997);
    const elapsed = Date.now() - start;
    console.log(result, elapsed);
}}
"""
    entry = "loop." + ext
    (root / entry).write_text(source, encoding="utf-8")

    def invoke(*args):
        env = dict(os.environ, LUMEN_VM_JIT_LOG="1")
        proc = subprocess.run([cli, *args], cwd=root, env=env, text=True,
                              capture_output=True, timeout=120)
        if proc.returncode:
            raise RuntimeError(proc.stderr or proc.stdout)
        return proc.stdout, proc.stderr

    report, _ = invoke("compile", entry, "--backend", "llvm")
    if f"{3 if typed else 0} guarded parameters" not in report:
        raise RuntimeError(f"Unexpected parameter guards for {entry}\n{report}")
    invoke("compile", entry, "--backend", "llvm", "--emit", "llvm-ir")
    bitcode = (root / "loop.bc").stat().st_size
    text = (root / "loop.ll").stat().st_size
    output, log = invoke("--llvm-bitcode", "loop.bc", entry)
    if "iterate: installed LLVM code" not in log:
        raise RuntimeError(f"LLVM code did not run for {entry}\n{log}")
    rows = [line.split() for line in output.splitlines()]
    if len(rows) != runs + 1:
        raise RuntimeError(output)
    # Discard the first invocation, including code installation.
    median = statistics.median(int(ms) for _, ms in rows[1:])
    print(f"{entry}   {median:g} ms median   .bc {bitcode:,} bytes   .ll {text:,} bytes")
    return [result for result, _ in rows]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--iterations", type=int, default=5_000_000)
    parser.add_argument("--runs", type=int, default=9)
    args = parser.parse_args()
    if args.iterations < 1 or args.runs < 1:
        parser.error("--iterations and --runs must be positive")
    with tempfile.TemporaryDirectory(prefix="lumen-llvm-") as tmp:
        js, ts = (measure(args.cli.resolve(), Path(tmp), ext, args.iterations, args.runs)
                  for ext in ("js", "ts"))
        if js != ts:
            raise RuntimeError("The two loops produced different results")
        print(f"Identical numeric results for {args.runs} runs of {args.iterations:,} iterations")


if __name__ == "__main__":
    main()
