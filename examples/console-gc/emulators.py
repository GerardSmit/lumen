"""Headless guest adapters. Each adapter runs in a separate timeout-limited process."""
import ctypes as c
import json
import os
from pathlib import Path
import subprocess
import sys
import time

import results

# The exit status for an emulator that never got to the guest.
NOT_STARTED = 75


class NotStarted(TimeoutError):
    pass


def desmume(cfg, image, manifest, output):
    os.environ.update(SDL_VIDEODRIVER="dummy", SDL_AUDIODRIVER="dummy")
    from desmume.emulator import DeSmuME

    emu = DeSmuME()
    mailbox = manifest.get("mailbox", 0)
    try:
        emu.open(str(image))
        for frame in range(cfg["frames"]):
            emu.cycle(with_joystick=False)
            if frame % 10:
                continue
            shot = emu.screenshot()
            if 0x02000000 <= mailbox <= 0x02400000 - 46:
                result = results.read_text(emu.memory.read(mailbox, mailbox + 46, 1, False), manifest)
                if result:
                    return result, "DS memory"
            bottom = shot.crop((0, shot.height // 2, shot.width, shot.height))
            result = results.read_screen(bottom, manifest)
            if result:
                return result, "grid"
        raise RuntimeError("no valid DS result within frame limit")
    finally:
        try:
            emu.screenshot().save(output / "screen.png")
        finally:
            emu.destroy()


class Game(c.Structure):
    _fields_ = [("path", c.c_char_p), ("data", c.c_void_p), ("size", c.c_size_t), ("meta", c.c_char_p)]


def read_ram(raw, manifest):
    result = results.read_text(raw, manifest)
    if result is None and manifest["platform"] == "md" and len(raw) % 2 == 0:
        # Some 68000 cores store each word in the host's byte order. Swap
        # complete words so an odd-addressed mailbox is handled as well.
        swapped = bytearray(len(raw))
        swapped[1::2], swapped[::2] = raw[::2], raw[1::2]
        result = results.read_text(swapped, manifest)
    return result


def libretro(cfg, image, manifest, output):
    """Use a core's public system RAM, serialization and video interfaces."""
    from PIL import Image

    name = Path(cfg["core"])
    if not name.is_absolute() and "LIBRETRO_DIRECTORY" in os.environ:
        name = Path(os.environ["LIBRETRO_DIRECTORY"]) / name
    core = c.CDLL(str(name))
    core.retro_api_version.restype = c.c_uint
    if core.retro_api_version() != 1:
        raise RuntimeError("unsupported libretro ABI")
    profile = c.create_string_buffer(os.fsencode(Path.home()))
    pix = 0
    video_frame = None
    capture = False

    @c.CFUNCTYPE(c.c_bool, c.c_uint, c.c_void_p)
    def environment(cmd, data):
        nonlocal pix
        if not data:
            return False
        if cmd in (9, 31):  # system and save directories
            c.c_void_p.from_address(data).value = c.addressof(profile)
            return True
        if cmd == 3:  # can duplicate frames
            c.c_bool.from_address(data).value = True
            return True
        if cmd == 10:  # pixel format
            pix = c.c_uint.from_address(data).value
            return pix in (0, 1, 2)
        return False

    @c.CFUNCTYPE(None, c.c_void_p, c.c_uint, c.c_uint, c.c_size_t)
    def video(buf, width, height, pitch):
        nonlocal video_frame
        if capture and buf and buf != c.c_void_p(-1).value and width and height:
            video_frame = (c.string_at(buf, pitch * height), width, height, pitch, pix)

    callbacks = {
        "environment": environment, "video_refresh": video,
        "audio_sample": c.CFUNCTYPE(None, c.c_int16, c.c_int16)(lambda *_: None),
        "audio_sample_batch": c.CFUNCTYPE(c.c_size_t, c.c_void_p, c.c_size_t)(lambda _, n: n),
        "input_poll": c.CFUNCTYPE(None)(lambda: None),
        "input_state": c.CFUNCTYPE(c.c_int16, c.c_uint, c.c_uint, c.c_uint, c.c_uint)(lambda *_: 0),
    }
    for key, value in callbacks.items():
        getattr(core, "retro_set_" + key)(value)
    core.retro_init()
    # PCSX-ReARMed opens PS-X executables from a file path.
    rom = None if manifest["platform"] == "psx" else c.create_string_buffer(image.read_bytes())
    game = Game(os.fsencode(image), c.addressof(rom) if rom else None, len(rom) - 1 if rom else 0, None)
    core.retro_load_game.restype = c.c_bool
    loaded = core.retro_load_game(c.byref(game))
    shot = None
    try:
        if not loaded:
            raise RuntimeError(f"libretro core refused {image.name}")
        system_ram = 2  # RETRO_MEMORY_SYSTEM_RAM
        core.retro_get_memory_data.argtypes = [c.c_uint]
        core.retro_get_memory_data.restype = c.c_void_p
        core.retro_get_memory_size.argtypes = [c.c_uint]
        core.retro_get_memory_size.restype = c.c_size_t
        core.retro_serialize_size.restype = c.c_size_t
        core.retro_serialize.argtypes = [c.c_void_p, c.c_size_t]
        core.retro_serialize.restype = c.c_bool
        size = core.retro_serialize_size()
        state = c.create_string_buffer(size) if 0 < size <= 32 << 20 else None
        for frame in range(cfg["frames"]):
            capture = frame % 20 == 0
            core.retro_run()
            if not capture:
                continue
            if video_frame:
                raw, w, h, stride, fmt = video_frame
                mode = ("BGR;15", "BGRX", "BGR;16")[fmt]
                shot = Image.frombytes("RGB", (w, h), raw, "raw", mode, stride, 1)
            # The core owns this range. Never retain a pointer across frames.
            ram_size = core.retro_get_memory_size(system_ram)
            if 0 < ram_size <= 32 << 20:
                ram = core.retro_get_memory_data(system_ram)
                if ram:
                    result = read_ram(c.string_at(ram, ram_size), manifest)
                    if result:
                        return result, "libretro RAM"
            if state is not None and core.retro_serialize(state, size):
                result = results.read_text(state.raw, manifest)
                if result:
                    return result, "libretro state"
            if shot is not None:
                result = results.read_screen(shot, manifest)
                if result:
                    return result, "grid"
        raise RuntimeError("no valid libretro result within frame limit")
    finally:
        if loaded:
            core.retro_unload_game()
        core.retro_deinit()
        if shot is not None:
            shot.save(output / "screen.png")


def enable_logging(profile, emulator):
    """Enable guest output only in the temporary profile for this boot."""
    if emulator == "azahar":
        path = profile / ".config/azahar-emu/qt-config.ini"
        text = ("[Miscellaneous]\nlog_filter=*:Info Debug.Emulated:Debug\nlog_filter\\default=false\n"
                "[UI]\nshowConsole=true\nshowConsole\\default=false\n")
    elif emulator == "cemu":
        # Cemu 2.6 CoreinitLogging is bit 17. Start directly in OpenGL
        # mode with an empty private MLC, without touching user settings.
        path = profile / ".config/Cemu/settings.xml"
        text = ("<content><logflag>131072</logflag><Graphic><api>0</api></Graphic>"
                "<check_update>false</check_update></content>\n")
    elif emulator == "ppsspp":
        path = profile / ".config/ppsspp/PSP/SYSTEM/ppsspp.ini"
        # Use the original PSP-1000 memory budget instead of the Slim default.
        text = "[SystemParam]\nPSPModel = 0\n\n[Log]\nPrintfEnabled = True\nPrintfLevel = 4\n"
    elif emulator:
        raise ValueError(f"unknown logging preset {emulator}")
    else:
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("x", encoding="utf-8") as file:
        file.write(text)


def log_tail(path):
    try:
        with path.open("rb") as reader:
            reader.seek(max(0, path.stat().st_size - 65536))
            return reader.read(65536)
    except FileNotFoundError:
        # Some emulators create their own log after startup.
        return b""


def command(cfg, image, manifest, output, timeout):
    """Consume debug output and, in an isolated virtual display only, the guest grid.

    With `start`, the emulator logs that line within so many seconds, before any guest code runs."""
    screen = None
    if cfg["kind"] == "window":
        import mss
        from PIL import Image
        screen = mss.mss()
        enable_logging(Path.home(), cfg.get("logging"))
    profile = Path.home()
    args = [s.replace("{image}", str(image)).replace("{profile}", str(profile)) for s in cfg["command"]]
    if str(image) not in args:
        raise ValueError("emulator command must take {image} as a separate argument")
    log = output / "emulator.log"
    guest_log = profile / ".local/share/Cemu/log.txt" if cfg.get("logging") == "cemu" else None
    shot = None
    with log.open("wb") as stream:
        process = subprocess.Popen(args, stdout=stream, stderr=subprocess.STDOUT, cwd=cfg.get("cwd", profile))
        try:
            begun = time.monotonic()
            deadline = begun + timeout
            start = cfg.get("start")
            while time.monotonic() < deadline:
                # Check for exit before reading. A short-lived log driver can
                # write its only result and exit between a read and a poll.
                exited = process.poll() is not None
                result = results.read_text(log_tail(log), manifest)
                if guest_log and not result:
                    result = results.read_text(log_tail(guest_log), manifest)
                if result:
                    return result, "debug log"
                if screen:
                    grab = screen.grab(screen.monitors[0])
                    shot = Image.frombytes("RGB", grab.size, grab.rgb)
                    result = results.read_screen(shot, manifest)
                    if result:
                        return result, "grid"
                if exited:
                    raise RuntimeError(f"emulator exited {process.returncode} before reporting")
                if start and any(start["log"].encode() in path.read_bytes()
                                 for path in (log, guest_log) if path and path.exists()):
                    start = None
                if start and time.monotonic() - begun > start["seconds"]:
                    raise NotStarted(f"the emulator did not start the guest in {start['seconds']} seconds")
                time.sleep(0.2)
            raise TimeoutError("no matching completion record")
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=4)
            if screen:
                screen.close()
            if guest_log:
                (output / "guest.log").write_bytes(log_tail(guest_log))
            if shot:
                shot.save(output / "screen.png")


def main():
    path = Path(sys.argv[1]).resolve()
    if path.parent != Path.home().resolve() or not path.parent.name.startswith("lumen-guest-"):
        raise ValueError("start the adapter through run_tests.py with a fresh guest profile")
    job = json.loads(path.read_text(encoding="utf-8"))
    cfg = job["driver"]
    output = Path(job["output"])
    manifest, image = results.load(Path(job["folder"]), job["platform"])
    if cfg["kind"] == "desmume":
        result, channel = desmume(cfg, image, manifest, output)
    elif cfg["kind"] == "libretro":
        result, channel = libretro(cfg, image, manifest, output)
    elif cfg["kind"] in ("window", "log"):
        result, channel = command(cfg, image, manifest, output, job["timeout"])
    else:
        raise ValueError(f"unknown driver {cfg['kind']}")
    (output / "guest.json").write_text(json.dumps({**result, "channel": channel}) + "\n", encoding="utf-8")


if __name__ == "__main__":
    try:
        main()
    except NotStarted as err:
        print(err)
        sys.exit(NOT_STARTED)
