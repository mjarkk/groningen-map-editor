#!/usr/bin/env python3
"""Lights for walkers and cyclists that have a phase of their own: how they get from an export into the installed level, without ever stopping the other signals.

usage: scripts/walk_lights.py test <level folder>                     does it hold together? exit code 1 and the reason if not
       scripts/walk_lights.py renew <level folder>                    car signals that are newer than the PACK go into it
       scripts/walk_lights.py put <level folder> <installed level>    install.py does all three
Such a light needs states the game does not have (WALK). It reads them from signalControllerDefinitions.json beside signals.json; with a state in
signals.json that it does not know, every signal of the map stops. So the two may never be apart, also not when only half of the steps ran:
  - signals.json of an export holds the car signals only, as always. Without put() the walk lights are dark and the rest works
  - PACK holds both files with the walk lights in them. The game does not read it, and install.py does not copy it
  - put() writes the definitions first and signals.json last, each in one move; without a PACK the old definitions go after signals.json is a plain one again
"""
import json
import math
import os
import sys

PACK, FILE, STATES = "signals_walk.json", "signals.json", "signalControllerDefinitions.json"
# settings/trafficSignals.json of the game (0.36 to now); there is no other place to look it up on a computer without the game
GAME = {"basicSlow", "basicStop", "greenFlashingTrafficLight", "greenTrafficLight", "none", "redFlashingTrafficLight", "redTrafficLight", "redYellowTrafficLight",
        "yellowFlashingTrafficLight", "yellowTrafficLight"}
ACTIONS = {"alert", "stop", "briefStop", "yield", "slow", "go", "none"}
COLOURS = {"red", "amber", "yellow", "green", "cyan", "blue", "white", "black"}


def load(path):
    if not os.path.exists(path):
        return None
    with open(path) as f:
        return json.load(f)


def faults(signals, extra, name=FILE):
    """What would stop the signals in the game. extra: the states beside those of the game, or None without that file."""
    bad = []
    states = (extra or {}).get("states") or {}
    for k, s in states.items():
        if not (isinstance(s.get("lights"), list) and len(s["lights"]) == 3 and set(s["lights"]) <= COLOURS and s.get("action", "none") in ACTIONS and s.get("duration", 0) > 0):
            bad.append(f"{STATES}: state {k} needs three lights, a duration and an action of the game")
    for c in signals.get("controllers", []):
        for q in c.get("states", []):
            if q["state"] not in GAME and q["state"] not in states:
                bad.append(f"{name}: {c['name']}: the game does not know the state {q['state']}, and " + (f"{STATES} has it not either" if extra else f"there is no {STATES}")
                           + ": all signals of the map would stop")
    ids = {k: [o.get("id") for o in signals.get(k, [])] for k in ("instances", "controllers", "sequences")}
    flat = [i for v in ids.values() for i in v]
    dup = sorted({i for i in flat if flat.count(i) > 1})
    if dup:
        bad.append(f"{name}: ids {dup} used more than once across instances/controllers/sequences")
    for o in signals.get("instances", []):
        if o.get("controllerId") not in ids["controllers"]:
            bad.append(f"{name}: {o['name']}: controllerId {o.get('controllerId')} is not a controller")
        if o.get("sequenceId") and o["sequenceId"] not in ids["sequences"]:
            bad.append(f"{name}: {o['name']}: sequenceId {o['sequenceId']} is not a sequence")
    for o in signals.get("sequences", []):
        for c in (c for ph in o["phases"] for c in ph["controllerIds"]):
            if c not in ids["controllers"]:
                bad.append(f"{name}: {o['name']}: phase controller {c} is not a controller")
    return bad or [f"{name}: {q}" for q in copies(signals)[1]]


def copies(signals):
    """A junction on the edge of tiles stands in the file once per tile, each with a clock of its own. -> (pairs of car lights at the same stop line, where they do not
    run the same phases in the same order: such a stop line shows green and red together)"""
    C = {c["id"]: [(q["state"], q["duration"]) for q in c["states"]] for c in signals.get("controllers", [])}
    Q = {q["id"]: q for q in signals.get("sequences", [])}
    cars = [o for o in signals.get("instances", []) if not o.get("walk") and o.get("sequenceId")]

    def run(o):
        q = Q[o["sequenceId"]]
        return (q["startTime"], q["ignoreTimer"], q["startDisabled"], [(p["totalDuration"], sorted(C[c] for c in p["controllerIds"])) for p in q["phases"]],
                [k for k, p in enumerate(q["phases"]) if o["controllerId"] in p["controllerIds"]])
    same = [(a, b) for k, a in enumerate(cars) for b in cars[k + 1:] if a["sequenceId"] != b["sequenceId"] and math.dist(a["pos"][:2], b["pos"][:2]) < 3
            and a["dir"][0] * b["dir"][0] + a["dir"][1] * b["dir"][1] > 0.9]
    return same, [f"{a['name']} and {b['name']} are the same light in two tiles, but do not run the same phases" for a, b in same if run(a) != run(b)]


def level_faults(root):
    """For an export, a frozen or an installed level: the files the game reads, and the PACK."""
    bad, plain, pack = [], load(f"{root}/{FILE}"), load(f"{root}/{PACK}")
    if plain:
        bad += faults(plain, load(f"{root}/{STATES}"))
    if pack is None:
        return bad
    if not isinstance(pack.get("signals"), dict) or not isinstance(pack.get("definitions"), dict):
        return bad + [f"{PACK}: needs both the signals and the definitions"]
    bad += faults(pack["signals"], pack["definitions"], PACK)
    if walks(plain or {}):
        bad.append(f"{FILE} of an export has walk lights: they belong in {PACK}, or the game stops all signals")
    if not walks(pack["signals"]):
        bad.append(f"{PACK} has no walk lights")
    cars = [o["name"] for o in pack["signals"]["instances"] if not o.get("walk")]
    if cars != [o["name"] for o in (plain or {}).get("instances", [])]:
        bad.append(f"{PACK} and {FILE} do not have the same car signals: not made together")
    return bad


def walks(signals):
    return [o for o in signals.get("instances", []) if o.get("walk")]


def save(path, data):
    with open(path + ".new", "w") as f:
        json.dump(data, f, indent=1)
    os.replace(path + ".new", path)


def renew(root):
    """The PACK is made once, signals.json grows with every new junction. What is only in signals.json is added with ids that are still free."""
    plain, pack = load(f"{root}/{FILE}"), load(f"{root}/{PACK}")
    if not plain or not pack:
        return []
    own, new = pack["signals"], {}
    kinds = ("controllers", "sequences", "instances")
    names = {k: {o["name"]: o for o in own.get(k, [])} for k in kinds}
    fresh = {k: [o for o in plain.get(k, []) if o["name"] not in names[k]] for k in kinds}
    if not any(fresh.values()):
        return []
    moved = [o["name"] for o in plain["instances"] if o["name"] in names["instances"] and math.dist(o["pos"], names["instances"][o["name"]]["pos"]) > 0.01]
    gone = {o["name"] for o in own["instances"] if not o.get("walk")} - {o["name"] for o in plain["instances"]}
    if moved or gone:
        return [f"{PACK}: car signals moved {moved} or gone {sorted(gone)} in {FILE}: make it again"]
    free = max(o["id"] for q in (own, plain) for k in kinds for o in q[k] if "id" in o) + 1
    for k in ("controllers", "sequences"):
        for o in plain[k]:
            there = names[k].get(o["name"])
            new[o["id"]] = there["id"] if there else free
            free += not there
    for o in fresh["controllers"]:
        own["controllers"].append({**o, "id": new[o["id"]]})
    for o in fresh["sequences"]:
        own["sequences"].append({**o, "id": new[o["id"]], "phases": [{**p, "controllerIds": [new[c] for c in p["controllerIds"]]} for p in o["phases"]]})
    for o in fresh["instances"]:
        own["instances"].append({**o, **{f: new.get(o[f], o[f]) for f in ("controllerId", "sequenceId") if f in o}, **({"id": free} if "id" in o else {})})
        free += "id" in o
    order = {o["name"]: i for i, o in enumerate(plain["instances"])}
    own["instances"].sort(key=lambda o: order.get(o["name"], len(order)))
    save(f"{root}/{PACK}", pack)
    print(f"walk lights: {len(fresh['instances'])} new car signals added to {PACK}")
    return []


def put(src, dest):
    bad = level_faults(src)
    if bad:
        return bad
    pack = load(f"{src}/{PACK}")
    if pack:
        save(f"{dest}/{STATES}", pack["definitions"])
        save(f"{dest}/{FILE}", pack["signals"])
        print(f"walk lights: {len(walks(pack['signals']))} signals with their states in {dest}")
    else:
        now, plain = load(f"{dest}/{FILE}"), load(f"{src}/{FILE}")
        if now and faults(now, None):  # not what install.py put there: a plain file first, then the definitions may go
            if not plain:
                return [f"{dest}/{FILE} needs {STATES}, and the export has no signals to put there: nothing removed"]
            save(f"{dest}/{FILE}", plain)
        if os.path.exists(f"{dest}/{STATES}"):
            os.remove(f"{dest}/{STATES}")
            print(f"walk lights: this export has none; {STATES} removed from the installed level")
    return level_faults(dest)


if __name__ == "__main__":
    if len(sys.argv) not in (3, 4) or sys.argv[1] not in (("test", "renew") if len(sys.argv) == 3 else ("put",)):
        sys.exit(__doc__)
    found = {"test": level_faults, "renew": renew, "put": put}[sys.argv[1]](*sys.argv[2:])
    for line in found:
        print(f"ERROR walk lights: {line}", file=sys.stderr)
    sys.exit(bool(found))
