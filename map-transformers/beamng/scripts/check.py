#!/usr/bin/env python3
"""Checks the files of a level before it goes into the game. What is binary, the models and what they load, `transformer check` reads.

usage: scripts/check.py <level folder>
Every line of items.level.json parses and is in the group of its folder; every model, material and texture that is named exists.
Textures (BeamNG's rules, from its TextureCooker and material editor): power of two and at least 16x16 (else the "IMPORT FAILED" checker); DDS in the format the
map needs (base colour sRGB, normal maps BC5, grey data maps BC4) with all mip levels. The game converts a PNG on the first load, which takes minutes: warned.
signals.json: ids unique across instances, controllers and sequences, every reference resolves, and every light state is one of the game or stands in
signalControllerDefinitions.json; the same for the walk lights kept apart (walk_lights.py).
Exit code 1 on any error."""
import glob
import struct
import json
import math
import os
import sys

import walk_lights

if len(sys.argv) != 2:
    sys.exit(__doc__)
LEVEL, ROOT = "groningen", sys.argv[1]
errors, warnings = [], []


def err(msg):
    if len(errors) < 40:
        print("ERROR", msg)
    errors.append(msg)


def warn(msg):
    if len(warnings) < 20:
        print("WARN", msg)
    warnings.append(msg)


SRGB = {72: "BC1 sRGB", 75: "BC2 sRGB", 78: "BC3 sRGB", 99: "BC7 sRGB", 29: "RGBA8 sRGB"}
NORMAL = {83: "BC5", 84: "BC5 signed"}
GREY = {80: "BC4", 81: "BC4 signed"}
LEGACY = {b"DXT1": 71, b"DXT3": 74, b"DXT5": 77, b"ATI1": 80, b"BC4U": 80, b"ATI2": 83, b"BC5U": 83}
BLOCK = {71: 8, 72: 8, 80: 8, 81: 8}  # bytes per 4x4 block; everything else listed here is 16
COLOR_KEYS = {"baseColorMap", "colorMap", "diffuseMap", "detailMap", "emissiveMap"}
NORMAL_KEYS = {"normalMap", "detailNormalMap", "clearCoatBottomNormalMap"}
tex_seen = {}


def pow2(n):
    return n >= 16 and n & (n - 1) == 0


def check_texture(mat, key, fp):
    if fp in tex_seen:
        return
    tex_seen[fp] = os.path.getsize(fp)
    low = fp.lower()
    want = "color" if key in COLOR_KEYS else "normal" if key in NORMAL_KEYS else "data"
    if low.endswith(".dds"):
        b = open(fp, "rb").read(148)
        if len(b) < 128 or b[:4] != b"DDS ":
            return err(f"material {mat}: {key} {fp}: not a DDS file")
        h, w = struct.unpack("<II", b[12:20])
        mips = max(1, struct.unpack("<I", b[28:32])[0])
        fourcc = b[84:88]
        fmt = struct.unpack("<I", b[128:132])[0] if fourcc == b"DX10" else LEGACY.get(fourcc)
        name = os.path.basename(fp)
        if not (pow2(w) and pow2(h)):
            err(f"{name}: {w}x{h}, BeamNG needs powers of two of at least 16 px")
        full = int(math.log2(max(w, h))) + 1
        if mips < full and "grn_palette_" not in name and "grn_sheet_" not in name:
            warn(f"{name}: {mips} mip levels of {full}")
        ok = {"color": SRGB, "normal": NORMAL, "data": GREY}[want]
        if key == "detailMap":  # linear, grey 0.5 = no change: the game's own materials mostly use .data here
            ok = {**SRGB, 98: "BC7 linear"}
        if fmt not in ok:
            (err if want != "data" else warn)(f"{name} ({key}): DXGI format {fmt} ({fourcc}), expected {'/'.join(ok.values())}")
        size, ww, hh = 0, w, h
        for _ in range(mips):
            size += max(1, (ww + 3) // 4) * max(1, (hh + 3) // 4) * BLOCK.get(fmt, 16)
            ww, hh = max(1, ww // 2), max(1, hh // 2)
        hdr = 148 if fourcc == b"DX10" else 128
        if fmt in SRGB or fmt in NORMAL or fmt in GREY or fmt in (71, 74, 77):
            if os.path.getsize(fp) < hdr + size:
                err(f"{name}: truncated ({os.path.getsize(fp)} bytes, expected {hdr + size})")
    elif low.endswith(".png"):
        with open(fp, "rb") as f:
            w, h = struct.unpack(">II", f.read(24)[16:])
        name = os.path.basename(fp)
        if not (pow2(w) and pow2(h)):
            err(f"{name}: {w}x{h}, BeamNG needs powers of two of at least 16 px (IMPORT FAILED checker otherwise)")
        if not low.endswith(f".{want}.png"):
            err(f"material {mat}: {key} {name} needs the .{want}.png suffix for the right colour space")
        cooked.append(name)
    else:
        err(f"material {mat}: {key} {fp}: unknown texture type")


cooked = []


def resolve(p):
    """/levels/<level>/x -> file in ROOT; None for paths outside this level (game assets)."""
    p = p.lstrip("/")
    pre = f"levels/{LEVEL}/"
    return f"{ROOT}/{p[len(pre):]}" if p.lower().startswith(pre.lower()) else None


mats = {}
for f in glob.glob(f"{ROOT}/**/*.materials.json", recursive=True):
    for k, m in json.load(open(f)).items():
        mats[m.get("mapTo", k)] = m
        for st in m.get("Stages", []):
            for key, v in st.items():
                if key.endswith("Map") and isinstance(v, str):
                    fp = resolve(v)
                    # the game's own levels name x.color.png and ship only x.color.dds
                    if fp and not os.path.exists(fp) and os.path.exists(os.path.splitext(fp)[0] + ".dds"):
                        fp = os.path.splitext(fp)[0] + ".dds"
                    if fp and not os.path.exists(fp):
                        err(f"material {k}: missing {key} {v}")
                    elif fp:
                        check_texture(k, key, fp)
# one id table for all three lists in trafficSignals.lua; a clash or dangling id hangs the loading screen forever, an unknown state stops all signals
for line in walk_lights.level_faults(ROOT):
    err(line)
classes, shapes, groups = {}, set(), {}
for f in sorted(glob.glob(f"{ROOT}/main/**/items.level.json", recursive=True)):
    gdir = os.path.relpath(os.path.dirname(f), f"{ROOT}/main")
    for n, line in enumerate(open(f), 1):
        if not line.strip():
            continue
        try:
            o = json.loads(line)
        except json.JSONDecodeError as e:
            err(f"{f}:{n} bad JSON: {e}")
            continue
        classes[o.get("class")] = classes.get(o.get("class"), 0) + 1
        if gdir != "." and o.get("__parent") != os.path.basename(gdir):
            err(f"{f}:{n} __parent {o.get('__parent')} != folder {os.path.basename(gdir)}")
        if o.get("class") == "SimGroup":
            groups[os.path.join(gdir, o["name"]) if gdir != "." else o["name"]] = True
        if o.get("class") == "TSStatic":
            shapes.add(o["shapeName"])
        if o.get("material") and o["class"] in ("GroundPlane",) and o["material"] not in mats:
            err(f"{f}:{n} material {o['material']} not defined")
for f in glob.glob(f"{ROOT}/main/*/**/items.level.json", recursive=True):
    g = os.path.relpath(os.path.dirname(f), f"{ROOT}/main")
    if g not in groups:
        err(f"group folder {g} is not declared by its parent's items.level.json")
for s in sorted(shapes):
    fp = resolve(s)
    if fp and not os.path.exists(fp):
        err(f"missing shape {s}")
# traffic lights, night lights, parking sites, AI roads: the fields the game's Lua looks for
objs = [json.loads(x) for f in glob.glob(f"{ROOT}/main/**/items.level.json", recursive=True) for x in open(f) if x.strip()]
sig = f"{ROOT}/signals.json"
names = {i["name"] for i in json.load(open(sig))["instances"]} if os.path.exists(sig) else set()
apart = {i["name"] for i in walk_lights.walks((walk_lights.load(f"{ROOT}/{walk_lights.PACK}") or {}).get("signals") or {})}
heads = [o for o in objs if "instanceColor2" in o]
for o in heads:
    if o.get("signalInstance") not in names | apart:
        warn(f"signal lens {o.get('name', o['position'])} has no signal instance: it stays dark")
if names and not heads:
    warn("signals.json has instances but no visible head switches with them")
n_night = sum(o.get("nightLight") == "1" and o.get("isEnabled") is False for o in objs)
for o in objs:
    if o["class"] == "DecalRoad" and (o["lanesLeft"] + o["lanesRight"] < 1 or o.get("autoLanes", True)):
        err(f"{o['name']}: lanes would be ignored (autoLanes)")
    # `on: always` in the map becomes isEnabled without nightLight (names.rs): meant to burn by day, such as in a foyer
    if o["class"] == "SpotLight" and o.get("nightLight") != "1" and o.get("isEnabled") is not True:
        err(f"{o['name']}: a light that is neither for the night nor always on")
spots = json.load(open(f"{ROOT}/city.sites.json"))["parkingSpots"] if os.path.exists(f"{ROOT}/city.sites.json") else []
if len({s_["name"] for s_ in spots}) != len(spots):
    err("city.sites.json: duplicate parking spot names")
beside = [0, 0]  # in a row the next space lies to the side (local X): as the game turns it (clockwise), and the other way round
for a_, b_ in zip(spots, spots[1:]):
    dx, dy = b_["pos"][0] - a_["pos"][0], b_["pos"][1] - a_["pos"][1]
    r_, w_ = math.hypot(dx, dy), 2 * math.atan2(a_["rot"][2], a_["rot"][3])
    if 2.0 < r_ < 3.2 and abs(math.sin(2 * w_)) > 0.5:
        for i_, g_ in enumerate((-w_, w_)):
            beside[i_] += abs(dx * math.cos(g_) + dy * math.sin(g_)) > 0.95 * r_
if beside[1] > beside[0]:
    err(f"city.sites.json: spaces are turned the wrong way ({beside[0]} pairs side by side in the game, {beside[1]} when mirrored)")
print(f"parking rows: {beside[0]} pairs side by side as the game turns them, {beside[1]} when mirrored")
print(f"signal lens groups {len(heads)} for {len(names)} signal instances; night lights {n_night}; "
      f"night lenses {sum(o.get('nightEmissive') == '1' for o in objs)}; parking spots {len(spots)}")
info = json.load(open(f"{ROOT}/info.json"))
for p in info.get("previews", []):
    if not os.path.exists(f"{ROOT}/{p}"):
        err(f"info.json preview {p} missing")
drops = {o.get("name") for o in map(json.loads, filter(str.strip, open(f"{ROOT}/main/MissionGroup/PlayerDropPoints/items.level.json")))}
for q in info.get("spawnPoints", []):
    if q["objectname"] not in drops:
        err(f"starting location {q['objectname']} of info.json is not in the level")
    if not os.path.exists(f"{ROOT}/{q['preview']}"):
        err(f"starting location {q['objectname']}: no picture {q['preview']}")
if info["defaultSpawnPointName"] not in drops:
    err(f"default starting location {info['defaultSpawnPointName']} is not in the level")
print(f"starting locations: {', '.join(q['translationId'] for q in info.get('spawnPoints', []))}")
if cooked:
    warn(f"{len(cooked)} PNG textures will be cooked by BeamNG on first load, e.g. {cooked[0]}")
texdir = f"{ROOT}/art/generated/tex"
if os.path.isdir(texdir):
    extra = [f for f in os.listdir(texdir) if not f.startswith(".") and f"{texdir}/{f}" not in tex_seen]
    if extra:
        warn(f"{len(extra)} files in art/generated/tex are not used by any material, e.g. {extra[0]}")
if tex_seen:
    big = sorted(tex_seen.items(), key=lambda kv: -kv[1])[:5]
    print(f"textures: {len(tex_seen)} files, {sum(tex_seen.values()) / 2**20:.0f} MB; largest: "
          + ", ".join(f"{os.path.basename(p)} {n / 2**20:.1f} MB" for p, n in big))
print(f"check {ROOT}: {sum(classes.values())} objects {dict(sorted(classes.items(), key=lambda kv: -kv[1]))}, "
      f"{len(shapes)} shapes, {len(mats)} materials, {len(errors)} errors, {len(warnings)} warnings")
sys.exit(1 if errors else 0)
