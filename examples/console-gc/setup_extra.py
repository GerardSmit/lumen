"""Additional Linux x64 console toolchains used by the hosted matrix."""
import json
import os
import shutil
import urllib.request

from setup_linux import fetch, run, ORAS


def install(target, root, cache):
    def archive(repo, rev, digest, name):
        dest = root / name
        dest.mkdir()
        data = fetch(cache, f"https://github.com/{repo}/archive/{rev}.tar.gz", digest)
        run("tar", "-xzf", data, "--strip-components=1", "-C", dest)
        return dest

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
        # This release is replaced in place. Resolve its digest before downloading.
        with urllib.request.urlopen("https://api.github.com/repos/Vita3K/Vita3K/releases/tags/continuous",
                                    timeout=60) as response:
            assets = json.load(response)["assets"]
        asset = next(item for item in assets if item["name"] == "ubuntu-latest.zip")
        sha = asset["digest"].removeprefix("sha256:")
        if len(sha) != 64 or len(bytes.fromhex(sha)) != 32:
            raise ValueError("invalid Vita3K release digest")
        print("Vita3K", asset["id"], sha)
        data = fetch(cache, "https://github.com/Vita3K/Vita3K/releases/download/continuous/ubuntu-latest.zip", sha)
        run("unzip", "-q", data, "-d", root / "vita")
        (root / "vita/Vita3K").chmod(0o755)
        (root / "bin/Vita3K").symlink_to(root / "vita/Vita3K")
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
                "-DARES_UNITY_CORES=OFF", cwd=src)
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
        version = "24~++20261215084652+e6b844c6e070-1~exp1~20261215084807.1994"
        for package, sha in {
            "clang-24": "770af3939feb37c8b1ac690ca60527945b8a7e0978204f732665c85e666dad2d",
            "libclang-common-24-dev": "36f608c736db6ae6dbd36656e0160776a39ca84b0199765c3f17c18ac16470ae",
            "libclang-cpp24": "850506b7b78f353ba192abe902aa8784f9d6aca4219f3848df88c988d4cb4224",
            "libllvm24": "1a5641566dca3288bccab57265b471fa70de97f05944f5edbac4e75858392976",
            "llvm-24": "a6217c85785613a43abc00a322a3934ca88a51d43b29b33fc9b6b6c95ad6816d",
        }.items():
            data = fetch(cache, "https://apt.llvm.org/noble/pool/main/l/llvm-toolchain-snapshot/"
                         f"{package}_{version}_amd64.deb", sha)
            run("dpkg-deb", "-x", data, root)
        for tool in ("clang-24", "llc-24"):
            (root / "bin" / tool).symlink_to(root / "usr/bin" / tool)
        lib = root / "usr/lib/x86_64-linux-gnu"
        return {"SGDK": sgdk, "M68K_PREFIX": "m68k-linux-gnu-", "LIBRETRO_DIRECTORY": lib / "libretro",
                "LD_LIBRARY_PATH": ":".join(filter(None, (str(lib), os.getenv("LD_LIBRARY_PATH"))))}
    raise ValueError(target)
