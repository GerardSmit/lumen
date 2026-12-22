"""Audit isolated, allocator-free lumen-vm feature combinations on Linux."""
import argparse
from collections import Counter
import json
import os
from pathlib import Path
import re
import subprocess

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
SUITES = [(), ("init",), ("traps",), ("math",), ("number-math",), ("init", "traps"), ("init", "traps", "math"),
          ("bytecode",), ("interpreter",), ("coro",)]
PORTABLE = {"bytecode", "interpreter", "coro"}


def run(*args, env=None, stdin=None):
    return subprocess.run(args, cwd=REPO, env=env, input=stdin, check=True,
                          text=True, stdout=subprocess.PIPE, timeout=300).stdout


def dependencies(dest, flags, env):
    """Audit the isolated build graph, including feature unification and build scripts."""
    dest.mkdir(parents=True, exist_ok=True)
    args = ["--locked", "-p", "lumen-vm", "--no-default-features"]
    if flags:
        args += ["--features", ",".join(flags)]
    tree = run("cargo", "tree", *args, "--edges", "normal,build", "--prefix", "none",
               "--format", "{p}|{f}", env=env)
    (dest / "dependencies.txt").write_text(tree, encoding="utf-8")
    names = {line.split()[0] for line in tree.splitlines() if "|" in line}
    selected = set(tree.splitlines()[0].split("|")[-1].split(","))
    allowed = {"lumen-vm"} | ({"libm"} if set(flags) & {"aot-math", "aot-number-math"} else set())
    expected_common = set()
    if "aot-number-math" in flags:
        expected_common.update(("portable-numbers", "ecma-math"))
    package = {"portable-package", "portable-package-builder", "portable-generator", "portable-reload"}
    if set(flags) & package:
        expected_common.update(("portable-hash", "portable-image"))
    if "portable-package-builder" in flags:
        expected_common.update(("image-writer", "alloc"))
    if set(flags) & {"aot-string", "portable-string"}:
        expected_common.update(("alloc", "portable-text", "portable-hash"))
    if expected_common:
        allowed.add("lumen-common")
        common = next((line for line in tree.splitlines() if line.startswith("lumen-common ")), "")
        if set(common.split("|")[-1].split(",")) != expected_common:
            raise ValueError(f"{flags} pulled unrelated common services: {tree}")
    if names != allowed or not set(flags) <= selected:
        raise ValueError(f"{flags} unexpected dependency tree {tree}")
    allowed_features = set(flags)
    if "aot-number-math" in flags:
        allowed_features.add("aot-math")
    if set(flags) & package:
        allowed_features.add("portable-package")
    if "portable-generator" in flags:
        allowed_features.add("portable-coro")
    if "portable-package" in allowed_features:
        allowed_features.update(("portable-interpreter", "alloc"))
    if "portable-interpreter" in allowed_features:
        allowed_features.add("portable-bytecode")
    if allowed_features & {"aot-jobs", "aot-delegate"}:
        allowed_features.add("aot-resume")
    if "aot-resume" in allowed_features:
        allowed_features.update(("aot-record", "aot-exception", "portable-coro"))
    if "aot-call" in flags:
        allowed_features.add("aot-record")
    if "aot-string" in flags:
        allowed_features.add("portable-string")
    if "aot-array-sum" in flags:
        allowed_features.add("aot-array")
    if "aot-number-map" in flags:
        allowed_features.add("aot-table")
    if "aot-table" in allowed_features:
        allowed_features.add("portable-table")
    if allowed_features & {"portable-table", "portable-string"}:
        allowed_features.add("alloc")
    if allowed_features & {"aot-call", "aot-exception", "aot-array", "aot-observe", "aot-managed", "aot-record", "aot-string", "aot-table"}:
        allowed_features.update(("aot-abi", "aot-managed", "heap-inline", "heap", "alloc"))
    if "gc-minimal" in flags:
        allowed_features.add("gc-embedded")
    extra = selected - allowed_features - {""}
    if extra:
        raise ValueError(f"{flags} unexpectedly enabled {extra}")
    return args


def build(dest, features):
    dest.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, RUSTFLAGS="-Cpanic=abort", CARGO_TARGET_DIR=str(dest.parent / "cargo"),
               CARGO_PROFILE_RELEASE_LTO="false", CARGO_PROFILE_RELEASE_OPT_LEVEL="s")
    flags = [("portable-" if name in PORTABLE else "aot-") + name for name in features]
    args = dependencies(dest, flags, env)
    build_log = run("cargo", "build", *args, "--lib", "--release", "--message-format=json", env=env)
    libs = [Path(f) for line in build_log.splitlines() if (obj := json.loads(line))["reason"] == "compiler-artifact"
            and obj["target"]["name"] == "lumen_vm" for f in obj["filenames"] if f.endswith(".rlib")]
    if len(libs) != 1:
        raise ValueError(f"expected a single VM library, got {libs}")
    lib = dest / "fixture.a"
    cfg = [arg for feat in features for arg in ("--cfg", "profile_" + feat.replace("-", "_"))]
    run("rustc", "--edition=2021", "-Cpanic=abort", "-Copt-level=s", "-Crelocation-model=static",
        "--extern", f"lumen_vm={libs[0]}", "-L", f"dependency={libs[0].parent / 'deps'}",
        *cfg, HERE / "profiles.rs", "-o", lib)
    elf = dest / "fixture.elf"
    # The first link has no libc, startup object, allocator or OS. Keep
    # every C ABI entry requested by this fixture through section GC.
    required = {"init": "lumen_v1_initialize", "traps": "lumen_trap", "math": "lumen_math_sqrt",
                "number-math": "lumen_math_imul"}
    roots = ["-Wl,-u," + required[name] for name in features if name in required]
    run("cc", "-nostdlib", "-static", "-no-pie", "-Wl,--gc-sections,-e,numeric_fixture",
        f"-Wl,-Map={dest / 'fixture.map'}", *roots, lib, "-o", elf)
    if run("nm", "-u", elf).strip():
        raise ValueError(f"{features} unresolved symbols")
    symbols = run("nm", "-g", "--defined-only", elf)
    (dest / "symbols.txt").write_text(symbols, encoding="utf-8")
    defined = Counter(line.split()[-1] for line in symbols.splitlines() if line.strip())
    for name, symbol in required.items():
        if defined[symbol] != int(name in features):
            raise ValueError(f"{features} wrong count for {symbol}")
    all_symbols = run("nm", "-C", elf)
    forbidden = ["heap", "collect", "managed", "bytecode::jit", "exec::native"]
    if not PORTABLE.intersection(features):
        forbidden.extend(("bytecode", "exec"))
    if re.search(r"(__rust_.*alloc|alloc::alloc::|lumen_(os|codegen)::)", all_symbols) or any(
            "lumen_vm::" + name in all_symbols for name in forbidden):
        raise ValueError(f"{features} retained managed or hosted code")
    # Use the same archive with an ordinary C process entry to run it.
    app = dest / "run"
    run("cc", "-no-pie", "-Wl,--gc-sections", "-x", "c", "-", "-x", "none", lib, "-o", app,
        stdin="unsigned numeric_fixture(unsigned); int main(void) { return numeric_fixture(16); }")
    subprocess.run([app], check=True, timeout=5)
    sizes = list(map(int, run("size", elf).splitlines()[-1].split()[:3]))
    return dict(zip(("text", "data", "bss"), sizes, strict=True), symbols=sorted(defined))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    out = parser.parse_args().out.resolve()
    for flags in (("portable-package",), ("portable-package-builder",),
                  ("portable-generator",), ("portable-reload",), ("portable-generator", "portable-reload"),
                  ("portable-string",), ("portable-table",), ("aot-string",), ("aot-table",), ("aot-number-map",), ("aot-record",),
                  ("aot-array", "aot-record", "aot-string", "aot-table", "aot-observe", "gc-minimal"),
                  ("aot-managed",), ("aot-array", "gc-embedded"), ("aot-array-sum",),
                  ("aot-resume",), ("aot-jobs",), ("aot-delegate",),
                  ("aot-call",), ("aot-exception",), ("aot-call", "aot-exception", "gc-minimal"),
                  ("aot-array", "aot-observe", "gc-minimal")):
        dependencies(out / "-".join(flags), flags, os.environ)
    reports = {}
    for group in SUITES:
        name = "-".join(group) or "core"
        reports[name] = build(out / name, group)
        print(name, reports[name], flush=True)
    (out / "profiles.json").write_text(json.dumps(reports, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
