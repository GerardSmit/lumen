#!/usr/bin/env python3
"""Check an isolated CLI selection against the resolved graph and an unstripped executable."""

import argparse
from pathlib import Path
import subprocess


ROOT = Path(__file__).resolve().parents[1]
LANGUAGES = {"js": "js", "py": "py", "luau": "luau", "gdscript": "gd", "pascal": "pascal", "cil": "cs"}
HOSTS = {"lumen-html", "lumen-html-js", "lumen-html-image", "lumen-html-text",
         "lumen-node", "lumen-repl", "lumen-web", "lumen-webstreams", "lumen-timers"}
FONTS = {"fontdue", "read-fonts", "rustybuzz", "ttf-parser", "wuff", "unicode-bidi", "unicode-script"}
BROWSER = {"parse-srcset", "mime_classifier", "content-security-policy", "urlpattern"}
DIGESTS = {"hkdf", "hmac", "scrypt", "pbkdf2", "sha3", "ripemd", "blake2", "sm3"}


def resolved(selection):
    output = subprocess.check_output(
        ["cargo", "tree", "--locked", "--color", "never", "--edges", "normal,build",
         "--prefix", "none", "--format", "{p}\t{f}", "-p", "lumen-cli",
         "--no-default-features", "--features", selection],
        cwd=ROOT, text=True,
    )
    packages = {}
    for line in output.splitlines():
        package, _, flags = line.partition("\t")
        name = package.split()[0]
        packages.setdefault(name, set()).update(flags.removesuffix(" (*)").split(","))
    return packages


def audit(selection, binary):
    packages = resolved(selection)
    flags = packages["lumen-cli"]
    # This profile family deliberately excludes all hosted extensions. Include
    # build dependencies so snapshot generation cannot pull them back in.
    disabled = HOSTS | FONTS | BROWSER | {
        "lumen-dap", "lumen-aot-macros", "lumen-standalone", "serialport", "ruzstd", "zstd", "zstd-sys",
    }
    native = "jit" in flags or "link" in flags or {"cil", "interop"} <= flags
    if "py" not in flags:
        disabled.update(DIGESTS | {"unicode-linebreak", "unicode-segmentation", "bzip2", "brotli", "lzma-rust2"})
    if "signing" not in flags:
        disabled.update({"lumen-crypto", "ed25519-dalek"})
    disabled.update("lumen-" + name for name in LANGUAGES if name not in flags)
    if "js" not in flags:
        disabled.update({"lumen-host", "lumen-runtime", "mediatype"})
    if "compile" not in flags:
        disabled.add("lumen-aot")
    if not native:
        disabled.add("lumen-codegen")

    unexpected = disabled.intersection(packages)
    if unexpected:
        raise SystemExit(f"{selection} unexpectedly includes {sorted(unexpected)}")

    def require(package, feature, expected):
        if (feature in packages.get(package, ())) != expected:
            raise SystemExit(f"{package}/{feature} expected {expected} in {selection}")

    require("lumen-vm", "hosted", True)
    require("lumen-cil", "frozen-literals", {"cil", "frozen-literals"} <= flags)
    # A compiler profile may know the ABI without shipping a second copy
    # of the services the program will link on its destination.
    for feature in ("default", "runtime", "aot-managed", "aot-init", "aot-math",
                    "aot-traps", "aot-array", "aot-record", "aot-string", "aot-table",
                    "aot-call", "aot-exception", "aot-resume", "aot-delegate", "aot-jobs", "aot-observe"):
        require("lumen-vm", feature, False)
    require("lumen-vm", "aot-abi", "llvm-managed" in flags)
    for component in ("vm", *LANGUAGES):
        package = "lumen-" + component
        if package not in packages:
            continue
        require(package, "jit", "jit" in flags)
        require(package, "llvm", "llvm" in flags)
        require(package, "aot-lowering", "llvm-managed" in flags)
        for part in ("control", "suspension", "delegation"):
            # A frontend may have no adapter for this capability. Any
            # enabled adapter still needs its corresponding CLI feature.
            if component == "vm" or "aot-" + part in packages[package]:
                require(package, "aot-" + part, "llvm-" + part in flags)
    require("lumen-bind", "freestanding", "llvm" in flags)
    require("lumen-codegen", "llvm", "llvm" in flags)
    for package in ("lumen-codegen", "lumen-vm"):
        require(package, "llvm-loop-simd", "llvm-loop-simd" in flags)
    require("lumen-codegen", "standalone-object", "link" in flags)
    require("lumen-crypto", "asymmetric", False)
    require("lumen-crypto", "native-signature", "signing" in flags)
    for service in ("default", "html", "web", "graphics", "webgl", "audio", "font", "text-layout", "caches",
                    "compress", "http-compression", "zstd", "web-encoding", "cookies", "csp"):
        require("lumen-common", service, False)
    for service in ("ucd", "public-key", "xml", "hash", "python", "bzip2", "brotli", "lzma"):
        require("lumen-common", service, "py" in flags)
    for service in ("entities", "url", "import-maps"):
        require("lumen-common", service, "js" in flags)
    for service in ("deflate", "regex", "unicode"):
        require("lumen-common", service, bool(flags & {"js", "py"}))
    require("lumen-common", "locale", bool(flags & {"intl", "cil"}))
    require("lumen-common", "mt19937", bool(flags & {"py", "pascal"}))
    require("lumen-common", "printf", bool(flags & {"gdscript", "py", "luau"}))
    require("lumen-common", "strftime", bool(flags & {"py", "luau"}))
    require("lumen-common", "dedent", bool(flags & {"py", "gdscript"}))
    require("lumen-common", "lua-patterns", "luau" in flags)
    require("lumen-common", "file-url", bool(flags & {"js", "cil"}))
    require("lumen-common", "sha1", bool(flags & {"py", "cil"}))
    require("lumen-common", "sha2", bool(flags & {"py", "jit", "aot"}))
    for service in ("default", "fonts", "http", "uv", "child"):
        require("lumen-os", service, False)
    for service in ("net", "channel", "ipc", "spawn", "syslog", "consts", "ident"):
        require("lumen-os", service, "py" in flags)
    require("lumen-os", "fault", "cil" in flags)
    require("lumen-os", "native-heap", {"cil", "interop"} <= flags)
    require("lumen-os", "vfs", bool(flags & {"js", "py"}))
    require("lumen-os", "native", "jit" in flags)
    require("lumen-os", "jitmem", native)
    require("lumen-cil", "interop", "cil" in flags and "interop" in flags)
    require("lumen-aot", "bundle", "js" in flags and "compile" in flags)
    for name in sorted(packages):
        if name.startswith("lumen-"):
            print(f"{name} {','.join(sorted(packages[name]))}")

    if binary is None:
        return
    version = subprocess.check_output([binary.resolve(), "--version"], text=True).splitlines()
    langs = ", ".join(label for feature, label in LANGUAGES.items() if feature in flags)
    if "languages: " + langs not in version:
        raise SystemExit(f"expected languages {langs!r}, got {version}")
    # GNU nm demangles both legacy and v0 Rust symbols. Use the VM as a
    # positive control so stripped binaries do not pass an absence check.
    symbols = subprocess.check_output(["nm", "-C", "--defined-only", binary], text=True)
    if "lumen_vm::" not in symbols:
        raise SystemExit("expected an unstripped CLI with demangled VM symbols")
    forbidden = [item.replace("-", "_") + "::" for item in disabled if item.startswith("lumen-")]
    forbidden += ["lumen_common::srcset::", "lumen_common::font::", "lumen_common::indexed_db::",
                  "lumen_common::bidi::", "lumen_os::fonts::", "lumen_os::http_body::"]
    if "js" not in flags:
        forbidden += ["lumen_common::url::", "lumen_common::import_maps::"]
    if "py" not in flags:
        forbidden += ["lumen_common::hash::", "lumen_os::net::"]
    if "llvm-managed" not in flags:
        forbidden += ["lumen_vm::bytecode::jit::llvm::scalar::managed::"]
    if "llvm" not in flags:
        forbidden += ["lumen_codegen::llvm::", "lumen_vm::bytecode::jit::llvm::"]
    if "jit" not in flags:
        forbidden.append("lumen_vm::bytecode::jit::")
    for item in forbidden:
        if item in symbols:
            raise SystemExit(f"unexpected linked symbols in {binary} for {item}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--features", required=True, help="frontends with optional jit, interop, llvm, aot, signing or link")
    parser.add_argument("--binary", type=Path, help="also inspect the matching unstripped ELF CLI with GNU nm")
    args = parser.parse_args()
    audit(args.features, args.binary)
