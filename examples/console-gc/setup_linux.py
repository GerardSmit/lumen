"""Install console SDKs and emulators in a new directory.

For Ubuntu 24.04 x86-64. Installs no system packages and needs no Docker
daemon. See TESTING.md for host dependencies.
"""
import argparse
import hashlib
from pathlib import Path
import platform
import shlex
import shutil
import subprocess
import tempfile

TARGETS = ("gc", "wii", "wiiu", "gba", "3ds")
EXTRA = ("ds", "psp", "psx", "vita", "n64", "md")

# Only the SDK layers of devkitPro's Linux amd64 images. No container
# entrypoint or third-party installation script runs on the build host.
SDK = {
    # devkitpro/devkitppc:20261102
    "devkitppc": ("fb5f9ba398dcc0db5f31c67dc2ffe7941de66d4e26179cccb04b8725d003bba7",
                  ["devkitPPC", "libogc", "wut", "tools/bin/elf2dol", "tools/bin/elf2rpl"]),
    # devkitpro/devkitarm:20260610
    "devkitarm": ("3c5026e520aeec9e208399f6d0a62098d5ee4c13d8cca97cdb9adbc6bb56a1c0",
                  ["devkitARM", "libctru", "libgba", "tools/bin/gbafix", "tools/bin/3dsxtool"]),
}
ORAS = ("https://github.com/oras-project/oras/releases/download/v1.3.0/oras_1.3.0_linux_amd64.tar.gz",
        "6cdc692f929100feb08aa8de584d02f7bcc30ec7d88bc2adc2054d782db57c64")
IMAGES = {
    "PPSSPPSDL": ("https://github.com/hrydgard/ppsspp/releases/download/v2.0/PPSSPP-v2.0-anylinux-x86_64.AppImage",
                  "3246e24f7eac5f53f19022bda9e75f59acce7e8c2f71ef1bf3718a20e3668ef7"),
    "dolphin-emu": ("https://dl.dolphin-emu.org/releases/2609b/dolphin-2609b-x64.AppImage",
                    "0552108226dd2cdb912973cafc6d94bb68b1a7495756e2d3024fce69ff376c4d"),
    "Cemu": ("https://github.com/cemu-project/Cemu/releases/download/v2.6/Cemu-2.6-x86_64.AppImage",
             "0c20c4aeb800bb13d9bab9474ef45a6f8fcde6402cad9b32ac2a1bbd03186313"),
    "azahar": ("https://github.com/azahar-emu/azahar/releases/download/2127.1.1/azahar.AppImage",
               "0338235f2391744ec4ce11b624e5d4b1ff59b344175f91d5e7d7c2c65fd59641"),
    "Vita3K": ("https://github.com/Vita3K/Vita3K-builds/releases/download/4833/Vita3K-x86_64.AppImage",
               "f7d2678d48be3889ef5f7f1957b8fb62e337e521a90adc26d23e19c1797b5631"),
}
MGBA = ("https://archive.ubuntu.com/ubuntu/pool/universe/m/mgba/libretro-mgba_0.10.2+dfsg-1.1build3_amd64.deb",
        "d3598e72cd4a0a74c46da7acce4d05828332d2d0ea60fde83702567af6b0c0f6")


# What an installation was made of, by digest.
FETCHED = "fetched.txt"


def run(*cmd, cwd=None, quiet=False, timeout=600):
    subprocess.run(cmd, check=True, timeout=timeout, cwd=cwd,
                   stdout=subprocess.DEVNULL if quiet else None)


def fetch(cache, url, sha, *, oras=None):
    """Check cached files too. Only complete, verified downloads enter the cache."""
    path = cache / sha
    print("Checking" if path.exists() else "Fetching", url, flush=True)
    with tempfile.TemporaryDirectory(dir=cache) as tmp:
        data = path if path.exists() else Path(tmp) / "download"
        if data != path:
            if oras:
                config = Path(tmp) / "public.json"
                config.write_text('{"auths":{}}', encoding="ascii")
                run(oras, "blob", "fetch", "--registry-config", config, "--output", data, url)
            else:
                run("curl", "--fail", "--silent", "--show-error", "--location", "--proto", "=https",
                    "--retry", "3", "--max-time", "540", "--output", data, url)
        digest = hashlib.sha256()
        with data.open("rb") as f:
            for chunk in iter(lambda: f.read(1024 * 1024), b""):
                digest.update(chunk)
        if digest.hexdigest() != sha:
            raise ValueError(f"SHA-256 mismatch for {url}, expected {sha}")
        if data != path:
            data.replace(path)
    with (cache / FETCHED).open("a", encoding="utf-8") as f:
        f.write(f"{sha}  {url}\n")
    return path


def install(root, cache, targets):
    root.mkdir(parents=True)
    cache.mkdir(parents=True, exist_ok=True)
    (cache / FETCHED).write_text("", encoding="utf-8")
    sdk = root / "devkitpro"
    sdk.mkdir()
    bin_dir = root / "bin"
    bin_dir.mkdir()
    env = {"DEVKITPRO": sdk}
    layers, apps = [], []
    if targets.intersection(EXTRA):
        import setup_extra
        if len(targets) != 1:
            raise ValueError("install each additional platform in its own directory")
        env.update(setup_extra.install(next(iter(targets)), root, cache))
    if "psp" in targets:
        apps.append("PPSSPPSDL")
    if "vita" in targets:
        apps.append("Vita3K")
    if targets & {"gc", "wii", "wiiu"}:
        layers.append("devkitppc")
        env.update(DEVKITPPC=sdk / "devkitPPC", WUT_ROOT=sdk / "wut")
    if targets & {"gc", "wii"}:
        apps.append("dolphin-emu")
    if "wiiu" in targets:
        apps.append("Cemu")
    if targets & {"3ds", "gba"}:
        layers.append("devkitarm")
        env.update(DEVKITARM=sdk / "devkitARM")
    if "3ds" in targets:
        apps.append("azahar")

    if layers:
        run("tar", "-xzf", fetch(cache, *ORAS), "-C", bin_dir, "oras")
    for image in layers:
        sha, entries = SDK[image]
        layer = fetch(cache, f"docker.io/devkitpro/{image}@sha256:{sha}", sha, oras=bin_dir / "oras")
        run("tar", "-xzf", layer, "--strip-components=2", "-C", sdk,
            *("opt/devkitpro/" + name for name in entries))
    for app in apps:
        folder = root / app
        folder.mkdir()
        image = fetch(cache, *IMAGES[app])
        # Do not change permissions of cache files. The temporary copy
        # can run without FUSE even when the cache is on a noexec mount.
        with tempfile.TemporaryDirectory(dir=folder) as tmp:
            executable = Path(tmp) / "emulator.AppImage"
            shutil.copyfile(image, executable)
            executable.chmod(0o700)
            run(executable, "--appimage-extract", cwd=folder, quiet=True)
        launcher = bin_dir / app
        entry = folder / "squashfs-root" / "AppRun"
        launcher.write_text(f'#!/bin/sh\nexec {shlex.quote(str(entry))} "$@"\n', encoding="utf-8")
        launcher.chmod(0o755)
    if "gba" in targets:
        run("dpkg-deb", "-x", fetch(cache, *MGBA), root / "mgba")
        env["LIBRETRO_DIRECTORY"] = root / "mgba/usr/lib/x86_64-linux-gnu/libretro"

    env["LUMEN_SDK_FETCHED"] = shutil.copy(cache / FETCHED, root)
    lines = [f"export {name}={shlex.quote(str(value))}" for name, value in env.items()]
    lines.append(f'export PATH={shlex.quote(str(bin_dir))}:"$PATH"')
    (root / "env.sh").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print("Activate in your shell with", "source", shlex.quote(str(root / "env.sh")))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True, help="new directory on a Linux filesystem")
    parser.add_argument("--cache", type=Path, help="optional reusable download directory")
    parser.add_argument("--only", nargs="+", choices=TARGETS + EXTRA, default=TARGETS)
    args = parser.parse_args()
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        parser.error("requires x86-64 Linux")
    if args.out.exists():
        parser.error("--out must be a new directory")
    with tempfile.TemporaryDirectory() as tmp:
        install(args.out.resolve(), (args.cache or Path(tmp)).resolve(), set(args.only))


if __name__ == "__main__":
    main()
