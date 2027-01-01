#!/usr/bin/env python3
"""Check an isolated CLI selection against the resolved graph and an unstripped executable."""

import argparse
from pathlib import Path
import subprocess


ROOT = Path(__file__).resolve().parents[1]
LANGUAGES = {"js": "js", "py": "py", "luau": "luau", "gdscript": "gd", "pascal": "pascal"}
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
    native = "jit" in flags or "link" in flags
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
    if "llvm" not in flags:
        disabled.add("lumen-llvm")

    unexpected = disabled.intersection(packages)
    if unexpected:
        raise SystemExit(f"{selection} unexpectedly includes {sorted(unexpected)}")

    def require(package, feature, expected):
        if (feature in packages.get(package, ())) != expected:
            raise SystemExit(f"{package}/{feature} expected {expected} in {selection}")

    require("lumen-vm", "hosted", True)
    # A compiler profile may know the ABI without shipping a second copy
    # of the services the program will link on its destination.
    for feature in ("default", "runtime", "aot-managed", "aot-init", "aot-math",
                    "aot-traps", "aot-array", "aot-record", "aot-string", "aot-table",
                    "aot-call", "aot-exception", "aot-resume", "aot-delegate", "aot-jobs", "aot-observe"):
        require("lumen-vm", feature, False)
    # Every frontend ends at Lumen IR, which describes its layouts with the ABI.
    for feature in ("ir", "aot-abi"):
        require("lumen-vm", feature, True)
    for component in ("vm", *LANGUAGES):
        package = "lumen-" + component
        if package not in packages:
            continue
        require(package, "jit", "jit" in flags)
        require(package, "llvm" if component == "vm" else "aot-dynamic", "llvm" in flags)
    if "llvm" in flags and "lumen-llvm" not in packages:
        raise SystemExit(f"{selection} needs lumen-llvm for llvm")
    require("lumen-llvm", "fast-codegen", "llvm-fast-codegen" in flags)
    stream = "llvm-stream-macho" in flags
    parallel = stream or "llvm-parallel-macho" in flags
    require("lumen-llvm", "stream-macho", stream)
    require("lumen-vm", "llvm-stream-macho", stream)
    require("lumen-llvm", "parallel-macho", parallel)
    require("lumen-vm", "llvm-parallel-macho", parallel)
    require("lumen-llvm", "loop-simd", "llvm-loop-simd" in flags)
    require("lumen-vm", "llvm-loop-simd", "llvm-loop-simd" in flags)
    require("lumen-codegen", "standalone-object", "link" in flags)
    require("lumen-crypto", "asymmetric", False)
    require("lumen-crypto", "native-signature", "signing" in flags)
    for service in ("default", "html", "web", "graphics", "webgl", "audio", "font", "text-layout",
                    "compress", "http-compression", "zstd", "web-encoding", "cookies", "csp"):
        require("lumen-common", service, False)
    streaming = "streaming" in flags
    for service in ("image-cache", "caches"):
        require("lumen-common", service, streaming and "js" in flags)
    feedback = "jit-profile" in flags
    require("lumen-common", "image-reader", streaming or feedback)
    require("lumen-os", "image-file", streaming or feedback)
    require("lumen-vm", "jit-profile", feedback)
    require("lumen-vm", "jit-profile-file", feedback)
    for package in ("lumen-runtime", "lumen-js"):
        require(package, "streaming", streaming and "js" in flags)
    for service in ("ucd", "public-key", "xml", "hash", "python", "bzip2", "brotli", "lzma"):
        require("lumen-common", service, "py" in flags)
    for service in ("entities", "url", "import-maps"):
        require("lumen-common", service, "js" in flags)
    require("lumen-common", "deflate", bool(flags & {"js", "py"}))
    # The compiler turns patterns into code for every language.
    for service in ("regex", "unicode"):
        require("lumen-common", service, bool(flags & {"js", "py", "llvm"}))
    require("lumen-common", "locale", "intl" in flags)
    require("lumen-common", "mt19937", bool(flags & {"py", "pascal"}))
    require("lumen-common", "printf", bool(flags & {"gdscript", "py", "luau"}))
    require("lumen-common", "strftime", bool(flags & {"py", "luau"}))
    require("lumen-common", "dedent", bool(flags & {"py", "gdscript"}))
    require("lumen-common", "lua-patterns", "luau" in flags)
    require("lumen-common", "file-url", "js" in flags)
    require("lumen-common", "sha1", "py" in flags)
    require("lumen-common", "sha2", bool(flags & {"py", "jit", "aot"}))
    for service in ("default", "fonts", "http", "uv", "child"):
        require("lumen-os", service, False)
    for service in ("net", "channel", "ipc", "spawn", "syslog", "consts", "ident"):
        require("lumen-os", service, "py" in flags)
    require("lumen-os", "fault", False)
    require("lumen-os", "native-heap", False)
    require("lumen-os", "vfs", True)
    require("lumen-os", "native", "jit" in flags)
    require("lumen-os", "jitmem", native)
    require("lumen-common", "allocator-pages", native)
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
    if "llvm" not in flags:
        forbidden += ["lumen_llvm::", "lumen_vm::bytecode::jit::llvm::"]
    if "jit-profile" not in flags:
        forbidden += ["lumen_vm::bytecode::jit::profile_file::", "lumen_vm::bytecode::jit::profile::persisted::"]
    if "jit" not in flags:
        forbidden.append("lumen_vm::bytecode::jit::")
    for item in forbidden:
        if item in symbols:
            raise SystemExit(f"unexpected linked symbols in {binary} for {item}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--features", required=True, help="frontends with optional jit, jit-profile, llvm, aot, signing or link")
    parser.add_argument("--binary", type=Path, help="also inspect the matching unstripped ELF CLI with GNU nm")
    args = parser.parse_args()
    audit(args.features, args.binary)
