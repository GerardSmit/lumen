"""Additional Linux x64 console toolchains used by the hosted matrix."""
import functools
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import urllib.error
import urllib.request

from setup_linux import fetch, run, ORAS

# The DS tools have this prefix built in.
WONDERFUL = Path("/opt/wonderful")
DS = {
    "https://wonderful.asie.pl/packages/rolling/linux/x86_64/wonderful.db": (
        "toolchain-gcc-arm-none-eabi-binutils", "toolchain-gcc-arm-none-eabi-gcc", "toolchain-gcc-arm-none-eabi-gcc-libs",
        "toolchain-gcc-arm-none-eabi-picolibc-generic", "runtime-gcc-libs", "runtime-musl", "runtime-zlib", "runtime-zstd"),
    "https://blocksds.skylyrac.net/packages/rolling/linux/x86_64/blocksds.db": ("blocksds-toolchain",),
}
LLVM = "https://apt.llvm.org/noble/"
# The release has a suite of its own once LLVM works on the next one.
LLVM_SUITES = ("llvm-toolchain-noble-24", "llvm-toolchain-noble")
LLVM_PACKAGES = ("clang-24", "libclang-common-24-dev", "libclang-cpp24", "libllvm24", "llvm-24")


def download(url):
    with urllib.request.urlopen(url, timeout=60) as response:
        return response.read()


# Some projects replace their builds in place and delete the old ones. Their
# index says which file there is now and what its digest has to be.

def release_asset(repo, tag, name):
    request = urllib.request.Request(f"https://api.github.com/repos/{repo}/releases/tags/{tag}")
    # Without one, all jobs behind the address of a runner share a small limit.
    if token := os.environ.get("GITHUB_TOKEN"):
        request.add_unredirected_header("Authorization", f"Bearer {token}")
    assets = json.loads(download(request))["assets"]
    asset = next(item for item in assets if item["name"] == name)
    return f"https://github.com/{repo}/releases/download/{tag}/{name}", asset["digest"].removeprefix("sha256:")


def pacman_packages(url, names):
    found = {}
    with tarfile.open(fileobj=io.BytesIO(download(url))) as index:
        for item in index:
            if not item.name.endswith("/desc"):
                continue
            text = index.extractfile(item).read().decode()
            fields = dict(part.split("\n", 1) for part in text.strip().split("\n\n") if "\n" in part)
            found[fields["%NAME%"]] = url.rpartition("/")[0] + "/" + fields["%FILENAME%"], fields["%SHA256SUM%"]
    return [found[name] for name in names]


def newer(a, b):
    """The one of two builds of a package that is newer."""
    return a if subprocess.run(["dpkg", "--compare-versions", a[0], "gt", b[0]]).returncode == 0 else b


def apt_packages(repo, suites, names):
    found = {}
    for suite in suites:
        try:
            index = download(f"{repo}dists/{suite}/main/binary-amd64/Packages").decode()
            break
        except urllib.error.HTTPError as e:
            if e.code != 404 or suite == suites[-1]:
                raise
    for part in index.split("\n\n"):
        fields = dict(line.split(": ", 1) for line in part.splitlines() if ": " in line and not line.startswith(" "))
        if fields:
            # Older builds stay in the index.
            found.setdefault(fields["Package"], []).append((fields["Version"], repo + fields["Filename"], fields["SHA256"]))
    newest = [functools.reduce(newer, found[name]) for name in names]
    if len({version for version, _, _ in newest}) != 1:
        raise ValueError(f"packages of different builds in {suite}")
    return [(url, sha) for _, url, sha in newest]


def vita3k():
    return release_asset("Vita3K/Vita3K", "continuous", "Vita3K-x86_64.AppImage")


def install(target, root, cache):
    def archive(repo, rev, digest, name):
        dest = root / name
        dest.mkdir()
        data = fetch(cache, f"https://github.com/{repo}/archive/{rev}.tar.gz", digest)
        run("tar", "-xzf", data, "--strip-components=1", "-C", dest)
        return dest

    if target == "ds":
        if not WONDERFUL.is_dir() or any(WONDERFUL.iterdir()):
            raise ValueError(f"{WONDERFUL} has to be an empty directory")
        for url, names in DS.items():
            for package in pacman_packages(url, names):
                run("tar", "-xJf", fetch(cache, *package), "-C", WONDERFUL)
        return {"WONDERFUL_TOOLCHAIN": WONDERFUL}

    if target == "psp":
        data = fetch(cache, "https://github.com/pspdev/pspdev/releases/download/v20261203/"
                     "pspdev-ubuntu-latest-x86_64.tar.gz",
                     "31a0ce300f9d8551fb0687a6272459216015dbdfabc2ecbfddb1ac4ce1e7d6b0")
        run("tar", "-xzf", data, "-C", root)
        return {"PSPDEV": root / "pspdev"}

    if target == "vita":
        run("tar", "-xzf", fetch(cache, *ORAS), "-C", root, "oras")
        digest = "30f044e8dea6f790692160e4b81550b43d573f72dcf25076fae902542d616891"
        layer = fetch(cache, "docker.io/vitasdk/vitasdk@sha256:" + digest, digest, oras=root / "oras")
        run("tar", "-xzf", layer, "-C", root, "usr/local/vitasdk")
        samples = archive("vitasdk/samples", "974d32bd751190b59100d8967ac7dabf825599e7",
                          "2e150516171c548329a178ff2431d5d7fb6db7e455102ba1fc3ac7fd5089bfdd", "samples")
        return {"VITASDK": root / "usr/local/vitasdk", "VITA_SAMPLES": samples}

    if target == "psx":
        data = fetch(cache, "https://github.com/Lameguy64/PSn00bSDK/releases/download/v0.24/"
                     "PSn00bSDK-0.24-Linux.zip",
                     "5ada7c9478d795b22bde96ee23d6869290c14a740bcde3d57c01c342a26ded35")
        run("unzip", "-q", data, "-d", root)
        core = archive("libretro/pcsx_rearmed", "e18c57469424764a191275868fa292da5899cb42",
                       "cab06e724c17d0b5122dcfa735d548f92fc5debc17a3a726ab792b8572024aff", "pcsx")
        run("make", "-j2", "-f", "Makefile.libretro", cwd=core)
        return {"PSN00BSDK": root / "PSn00bSDK-0.24-Linux", "LIBRETRO_DIRECTORY": core}

    if target == "n64":
        data = fetch(cache, "https://github.com/DragonMinded/libdragon/releases/download/"
                     "toolchain-continuous-prerelease/gcc-toolchain-mips64-amd64.deb",
                     "fac8e6572493a66468b7d45df41b042f90b1a630ec96aa218bd5fb1f320a0a4d")
        run("dpkg-deb", "-x", data, root)
        sdk = root / "opt/libdragon"
        src = archive("DragonMinded/libdragon", "e356bf3f56f7afbf7e5246329562f145965cfdfc",
                      "298e1e955c7af4088b23908802b611a4736b0d1d5456980d2331bcbbfefff91e", "dragon")
        os.environ["N64_INST"] = str(sdk)
        os.environ["PATH"] = str(sdk / "bin") + ":" + os.environ["PATH"]
        run("make", "-j2", "install", cwd=src)
        run("make", "-C", "tools", "n64tool", cwd=src)
        shutil.copy2(src / "tools/n64tool", sdk / "bin")
        cached = cache / "ares-v148-linux-x64"
        if not (cached / "bin/ares").exists():
            src = archive("ares-emulator/ares", "refs/tags/v148",
                          "6d4370c39a2e43f20a934ea86b99aec3315170634f12240a1255c0ac61447d99", "ares")
            run("cmake", "-B", "build", "-G", "Ninja", "-DCMAKE_BUILD_TYPE=Release",
                "-DARES_CORES=n64;md", "-DENABLE_IPO=OFF", "-DARES_ENABLE_LIBRASHADER=OFF",
                "-DARES_UNITY_CORES=OFF", "-DARES_BUILD_LOCAL=OFF", cwd=src)
            run("cmake", "--build", "build", "-j2", cwd=src, timeout=3600)
            shutil.copytree(src / "build/rundir", cached)
        # setup_linux may discard a temporary cache as soon as setup returns.
        shutil.copytree(cached, root / "rundir")
        (root / "bin/ares").symlink_to(root / "rundir/bin/ares")
        return {"N64_INST": sdk}

    if target == "md":
        sgdk = archive("Stephane-D/SGDK", "ef9292c03fe33a2f8af3a2589ab856a53dcef35c",
                       "8904f9bc2f9dd02514bf5e7cc85bb37b5345f74aa9984ae8122a796f6eed9696", "sgdk")
        data = fetch(cache, "https://archive.ubuntu.com/ubuntu/pool/multiverse/g/genesisplusgx/"
                     "libretro-genesisplusgx_1.7.4+git20221128-1_amd64.deb",
                     "bba91958c5127637c499ca159ee8bb71e4c60a12d31421cc00b5d942f75a5316")
        run("dpkg-deb", "-x", data, root)
        # Match the M68000 passes in m68000.py without replacing host LLVM.
        for package in apt_packages(LLVM, LLVM_SUITES, LLVM_PACKAGES):
            data = fetch(cache, *package)
            run("dpkg-deb", "-x", data, root)
        for tool in ("clang-24", "llc-24"):
            (root / "bin" / tool).symlink_to(root / "usr/bin" / tool)
        lib = root / "usr/lib/x86_64-linux-gnu"
        return {"SGDK": sgdk, "M68K_PREFIX": "m68k-linux-gnu-", "LIBRETRO_DIRECTORY": lib / "libretro",
                "LD_LIBRARY_PATH": ":".join(filter(None, (str(lib), os.getenv("LD_LIBRARY_PATH"))))}
    raise ValueError(target)
