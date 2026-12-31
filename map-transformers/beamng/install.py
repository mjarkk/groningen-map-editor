#!/usr/bin/env python3
"""Turns the map of the Groningen map editor into a level for BeamNG.drive and puts it into the game.

usage: python install.py              make the level, check it, install it as "Groningen"
       python install.py --build      the same without installing: the level stays in build/groningen
       python install.py --ready      install what --build left there and passed the checks
       python install.py --back       the version that was installed before this one
The map is what the editor stores as published tiles; edits that are not published yet are not in it. The editor may stay open.
EDITOR_STORE and BEAMNG_USER override the folder of the editor and the game's user folder (the default is that of Steam as a Flatpak).
Takes up to 24 GB of memory. Stops while the game runs. World Editor work in main/MissionGroup/manual and art/manual of the installed level stays."""
import glob
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
STORE = os.environ.get("EDITOR_STORE") or os.path.expanduser("~/.local/share/groningen-map-editor")
USER = os.environ.get("BEAMNG_USER") or os.path.expanduser("~/.var/app/com.valvesoftware.Steam/.local/share/BeamNG/BeamNG.drive/current")
LEVEL = "groningen"
DEST = f"{USER}/mods/unpacked/{LEVEL}/levels/{LEVEL}"
READY, BACK, MAP = f"{HERE}/build/{LEVEL}", f"{HERE}/build/previous/{LEVEL}", f"{HERE}/build/map"
CHECKED = f"{READY}.checked"
TRANSFORMER = f"{HERE}/target/release/transformer"
OWN = ("main/MissionGroup/manual", "art/manual")


def script(name, *args):
    return [sys.executable, f"{HERE}/scripts/{name}.py", *args]


def run(*cmd):
    if subprocess.run(cmd).returncode:
        sys.exit(f"stopped: {' '.join(map(os.path.basename, cmd[:2]))} failed (above); nothing installed")


def snapshot():
    """The map as it is published now. Others go on publishing during the build, and the checks have to compare the level with the map it was made from."""
    shutil.rmtree(MAP, ignore_errors=True)
    os.makedirs(f"{MAP}/map")
    os.symlink(f"{STORE}/blobs", f"{MAP}/blobs")
    for old in glob.glob(f"{STORE}/map/before-*"):
        os.symlink(old, f"{MAP}/map/{os.path.basename(old)}")
    shutil.copy2(f"{STORE}/map/tiles.json", f"{MAP}/map/tiles.json")


def build():
    if os.path.exists(CHECKED):
        os.remove(CHECKED)
    subprocess.run(["cargo", "build", "--release", "--quiet"], check=True, cwd=HERE)
    snapshot()
    run(TRANSFORMER, "level", READY, "--map", MAP)
    # The pictures of the starting locations are not in the map
    shutil.copytree(f"{HERE}/data/spawns", f"{READY}/art/generated/spawns", dirs_exist_ok=True)
    run(*script("clear_bays", READY))
    run(*script("walk_lights", "renew", READY))
    checks = [[TRANSFORMER, "check", READY, MAP], [TRANSFORMER, "hidden", READY, f"{HERE}/build/hidden.json", MAP], script("check", READY),
              script("walk_lights", "test", READY)]
    if any([p.wait() for p in [subprocess.Popen(c) for c in checks]]):
        sys.exit("the checks found errors (above): nothing installed")
    open(CHECKED, "w").close()


def playing():
    return subprocess.run(["pgrep", "-f", r"/BinLinux/BeamNG\.drive\.x64 |/Bin64/BeamNG\.drive\.x64"], stdout=subprocess.DEVNULL).returncode == 0


def install(src):
    if playing():
        sys.exit("BeamNG is running: nothing installed. Close it and run this again.")
    if os.path.exists(DEST) and src != BACK:
        shutil.rmtree(BACK, ignore_errors=True)
        os.makedirs(os.path.dirname(BACK), exist_ok=True)
        run("cp", "-a", "--reflink=auto", DEST, BACK)
    os.makedirs(DEST, exist_ok=True)
    keep = [f"--exclude=/{o}/" for o in OWN]
    if src != BACK:
        keep.append("--exclude=/signals_walk.json")
    run("rsync", "-a", "--delete", *keep, f"{src}/", f"{DEST}/")
    for o in OWN:
        os.makedirs(f"{DEST}/{o}", exist_ok=True)
    manual = f"{DEST}/{OWN[0]}/items.level.json"
    if not os.path.exists(manual):
        open(manual, "w").close()
    if src != BACK:
        run(*script("walk_lights", "put", src, DEST))
    print(f"installed: {DEST}\nstart BeamNG, Freeroam, Groningen; afterwards scripts/log.sh shows what the game complained about")


if __name__ == "__main__":
    unknown = [a for a in sys.argv[1:] if a not in ("--build", "--ready", "--back")]
    if unknown:
        sys.exit(f"unknown argument(s) {' '.join(unknown)}: nothing done. Use --build, --ready, --back, or none to build and install.")
    if "--back" in sys.argv:
        if not os.path.exists(BACK):
            sys.exit("there is no earlier version")
        install(BACK)
    elif "--ready" in sys.argv:
        if not os.path.exists(CHECKED):
            sys.exit("there is no finished build that passed the checks: run --build first")
        install(READY)
    else:
        if "--build" not in sys.argv and playing():
            sys.exit("BeamNG is running: nothing done. Close it and run this again, or use --build.")
        build()
        if "--build" not in sys.argv:
            install(READY)
