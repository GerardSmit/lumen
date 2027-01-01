"""Link one LLVM program on macOS or Linux. See docs/llvm.md."""
import argparse
import json
from pathlib import Path
import os
import shutil
import subprocess
import sys
import tempfile

from programs import compile_command, HERE, PROGRAMS


def standalone(lumen, entry, output, target_dir, clang="clang", *, managed=False, strip=True, compact=False):
    """Build one native executable using the compiler’s requested VM profile."""
    if entry.resolve() == output.resolve() or (output.exists() and entry.samefile(output)):
        raise ValueError("the executable would overwrite its source")
    with tempfile.TemporaryDirectory() as tmp:
        obj = Path(tmp) / "program.o"
        cmd = compile_command(lumen, entry, obj, "obj") + ["--llvm-opt", "size", "--llvm-runtime-manifest"]
        if not managed:
            cmd.append("--llvm-standalone")
        built = subprocess.run(cmd, stderr=subprocess.PIPE, text=True)
        sys.stderr.write(built.stderr)
        built.check_returncode()
        link = [clang, "-Oz", "-ffunction-sections", "-fdata-sections", "-DLUMEN_HOSTED", PROGRAMS / "driver.c", obj]
        manifest = json.loads(obj.with_suffix(".runtime.json").read_bytes())
        if manifest["version"] != 1:
            raise ValueError("unsupported runtime manifest")
        if manifest["abi"] == "output" and not managed:
            link.append("-DLUMEN_OUTPUT_ONLY")
        elif manifest["abi"] == "managed":
            features = [*manifest["features"], "aot-specialize"]
            selection = ",".join(map(str, manifest["intrinsics"]))
            if "aot-fiber" not in features:
                link.append("-DLUMEN_NO_JOBS")
                if not {"aot-lib-basic", "aot-lib-clock"}.intersection(features):
                    link.append("-DLUMEN_NO_CLOCK")
            cargo = ["cargo"]
            options = []
            archive = target_dir
            env = dict(os.environ, CARGO_PROFILE_RELEASE_OPT_LEVEL="z", LUMEN_AOT_INTRINSICS=selection)
            # A shared archive must never inherit a previous image restriction.
            env.pop("LUMEN_AOT_IMAGE", None)
            if "image" in manifest:
                env["LUMEN_AOT_IMAGE"] = str(manifest["image"])
            if compact:
                # The stock sysroot is built for speed. Rebuild only the two
                # no_std libraries used by the target with the same size policy.
                host = subprocess.check_output(["rustc", "+nightly", "--print", "host-tuple"], text=True).strip()
                cargo.append("+nightly")
                options = ["--target", host, "-Zbuild-std=core,alloc", "-Zbuild-std-features=optimize_for_size"]
                archive /= host
                key = "CARGO_ENCODED_RUSTFLAGS" if "CARGO_ENCODED_RUSTFLAGS" in env else "RUSTFLAGS"
                sep = "\x1f" if key == "CARGO_ENCODED_RUSTFLAGS" else " "
                env[key] = sep.join(filter(None, [env.get(key), "-Zunstable-options", "-Cpanic=immediate-abort"]))
            subprocess.run([*cargo, "build", "--release", "--manifest-path", HERE / "Cargo.toml", *options,
                            "--target-dir", target_dir, "--features", ",".join("lumen-vm/" + f for f in features)],
                           env=env, check=True)
            link.extend(["-DLUMEN_NO_CLASS_CACHE", archive / "release" / "liblumen_console_gc.a"])
            if sys.platform == "darwin":
                link.append("-Wl,-stack_size,0x1000000")
            else:
                link.append("-lm")
        else:
            raise ValueError("compiler did not report a standalone ABI")
        link.extend(["-Wl,-dead_strip"] if sys.platform == "darwin" else ["-Wl,--gc-sections"])
        executable = Path(tmp) / "app"
        subprocess.run([*link, "-o", executable], check=True)
        if strip:
            subprocess.run(["strip", executable], check=True)
        shutil.copy2(executable, output)
        print(f"{output} ({output.stat().st_size} bytes)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("entry", type=Path)
    parser.add_argument("--lumen", default="lumen-cli")
    parser.add_argument("-o", "--output", type=Path, required=True)
    parser.add_argument("--managed", action="store_true", help="always link the VM context, heap and GC")
    parser.add_argument("--compact", action="store_true", help="rebuild core and alloc for size (requires nightly and rust-src)")
    parser.add_argument("--target-dir", type=Path, default=Path("target/standalone"))
    standalone(**vars(parser.parse_args()))
