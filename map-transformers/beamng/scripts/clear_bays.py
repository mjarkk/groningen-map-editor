#!/usr/bin/env python3
"""Keep the parking spots of a built level out of the way of the traffic: called by install.py, on the level that goes into the game.

The spots are measured once, with the lanes of that day; every later repair that moves a lane off a kerb or wall can lay it through a row of bays.
The game keeps a parked car within its spot and takes no car that is larger, so a spot that is free of the lanes blocks nothing.
A spot that a car driving past would touch gets smaller on the side of the lane; the other sides stay, so nothing new comes to stand in it.
What is still in the way at the smallest size is left out and named: there the lane lies wrong, repair that. The map keeps them all.

usage: scripts/clear_bays.py <folder of a level> [--dry]"""
import collections
import glob
import json
import math
import os
import sys

import numpy as np
import shapely
from scipy import ndimage

DS = 0.05  # m between the points of a lane
HALF_CAR = 0.95
FREE = HALF_CAR + 0.02
WIDTH, LENGTH = 1.9, 4.3  # m: smaller than this and most cars of the game are refused
STEP = 0.05
HEAD = 3.0  # m before a dead end that count as turning, not as driving past
TOUCH = 0.1  # m: a spot that is at its smallest may reach this far into the path


def ai_roads(root):
    """All roads that the traffic of the game knows"""
    for path in sorted(glob.glob(f"{root}/main/MissionGroup/generated/*ai_roads/items.level.json")):
        with open(path) as f:
            yield from (o for o in map(json.loads, filter(str.strip, f)) if o.get("class") == "DecalRoad")


def resample(P, ds=DS):
    s = np.r_[0, np.cumsum(np.linalg.norm(np.diff(P[:, :2], axis=0), axis=1))]
    q = np.linspace(0, s[-1], max(3, int(round(s[-1] / ds)) + 1))
    return np.stack([np.interp(q, s, P[:, k]) for k in range(P.shape[1])], 1)


def to_the_right(P):
    d = np.gradient(P[:, :2], axis=0)
    d /= np.maximum(np.linalg.norm(d, axis=1, keepdims=True), 1e-9)
    return np.stack([d[:, 1], -d[:, 0]], 1)


def lanes(road):
    """The points of each lane in the direction of its traffic, the outermost on the right first"""
    n = np.array(road["nodes"], float)
    if len(n) < 2 or np.linalg.norm(np.diff(n[:, :2], axis=0), axis=1).sum() < 0.5:
        return
    C, count = resample(n), road["lanesLeft"] + road["lanesRight"]
    if len(C) > 200:  # rounded corners, same end points
        q = np.pad(C[:, :2], ((80, 80), (0, 0)), mode="reflect", reflect_type="odd")
        C[:, :2] = ndimage.gaussian_filter1d(q, 1.0 / DS, axis=0)[80:-80]
    for k in range(count):
        back = k >= road["lanesRight"]
        j, D = (k - road["lanesRight"], C[::-1]) if back else (k, C)
        off = np.minimum(D[:, 3] / 2 - (j + 0.5) * D[:, 3] / count, np.maximum(D[:, 3] / 2 - 1.25, 0))
        yield D, np.column_stack([D[:, :2] + to_the_right(D) * off[:, None], D[:, 2]])


def turn(p, q):
    """The way from the end p of one lane into the start q of another, None where nobody turns"""
    if min(len(p), len(q)) < 40:
        return None
    t0, t1 = p[-1] - p[-20], q[19] - q[0]
    cosv = (t0[:2] @ t1[:2]) / max(np.linalg.norm(t0[:2]) * np.linalg.norm(t1[:2]), 1e-9)
    if cosv < -0.75:
        return None
    if cosv > 0.97 and np.linalg.norm(p[-1, :2] - q[0, :2]) < 1.5:
        k = min(int(2 / DS), len(p) // 2, len(q) // 2)
    else:
        k = min(len(p), len(q)) * 2 // 3
    A, B = p[-k], q[k - 1]
    M = (p[-1] + q[0]) / 2
    if cosv < 0.9:  # corner of the two lanes instead of the middle of the junction
        det = t0[0] * -t1[1] + t1[0] * t0[1]
        if abs(det) > 1e-9:
            w = B[:2] - A[:2]
            s = (w[0] * -t1[1] + t1[0] * w[1]) / det
            X = A[:2] + s * t0[:2]
            if np.linalg.norm(X - M[:2]) < 6:
                M = np.r_[X, M[2]]
    u = np.linspace(0, 1, 40)[:, None]
    return resample(np.concatenate([p[:-k], (1 - u) ** 2 * A + 2 * u * (1 - u) * M + u ** 2 * B, q[k:]]))


def driven(roads):
    """[(kind, name of the road or "a>b" on a turn from one into the next, points)]"""
    out, ends = [], collections.defaultdict(list)
    for i, r in enumerate(roads):
        for k, (D, P) in enumerate(lanes(r)):
            out.append(("lane", r["name"], P))
            for way, p in (("out", D[0]), ("in", D[-1])):
                ends[round(p[0] * 5), round(p[1] * 5), round(p[2])].append((way, i, k, r["name"], P))
    m = int(9 / DS)
    for node in ends.values():
        for _, i, k, a, P in (e for e in node if e[0] == "in"):
            for _, j, l, b, Q in (e for e in node if e[0] == "out"):
                if i != j and not (k and l and k != l):
                    way = turn(P[-m:], Q[:m])
                    if way is not None:
                        out.append(("turn", f"{a}>{b}", way))
    return out


def paths(roads):
    """[(name of the road, "a>b" on a turn from one into the next, points (n, 3))] of all that is driven on public roads"""
    public = {r["name"] for r in roads if not r.get("gatedRoad") and r["drivability"] >= 0.4}
    runs = driven(roads)
    key = lambda p: (round(p[0], 1), round(p[1], 1))
    ends = collections.Counter(key(r["nodes"][e]) for r in roads for e in (0, -1))
    dead = [r["nodes"][e][:2] for r in roads for e in (0, -1) if ends[key(r["nodes"][e])] == 1]
    out = []
    for kind, road, P in runs:
        if kind == "lane" and dead:  # nobody drives past the bays at the head of a dead end
            far = np.min([np.hypot(*(P[:, :2] - d).T) for d in dead if math.dist(d, P[0, :2]) < 6 or math.dist(d, P[-1, :2]) < 6] or [np.full(len(P), 99.0)], 0)
            P = P[far > HEAD]
        if len(P) > 1 and all(n in public for n in road.split(">")):
            out.append((road, P))
    return out


class Traffic:
    def __init__(self, roads):
        self.names, self.P = zip(*paths(roads))
        self.lines = [shapely.LineString(p[:, :2]) for p in self.P]
        self.tree = shapely.STRtree(self.lines)

    def near(self, s):
        """Numbers of the paths on which a car touches this spot"""
        x, y, z = s["pos"]
        return [k for k in self.tree.query(box(s), predicate="dwithin", distance=HALF_CAR) if abs(self.P[k][np.hypot(*(self.P[k][:, :2] - (x, y)).T).argmin(), 2] - z) < 2]


def box(s, ends=(0, 0, 0, 0)):
    """The spot as a polygon, with so many metres off its left, right, back and front"""
    a = -2 * math.atan2(s["rot"][2], s["rot"][3])
    c, d, w, l = math.cos(a), math.sin(a), s["scl"][0] / 2, s["scl"][1] / 2
    x, y = s["pos"][:2]
    u0, u1, v0, v1 = -w + ends[0], w - ends[1], -l + ends[2], l - ends[3]
    return shapely.Polygon([(x + u * c - v * d, y + u * d + v * c) for u, v in ((u0, v0), (u1, v0), (u1, v1), (u0, v1))])


def smaller(s, lines):
    """The largest spot within this one that is free of the lines; None when a car would still touch it by more than TOUCH"""
    w, l = (max(0, int((have - least) / STEP + 1e-6)) for have, least in zip(s["scl"], (WIDTH, LENGTH)))
    cuts = [(i * STEP, j * STEP) for i in range(w + 1) for j in range(l + 1)]
    best = HALF_CAR - TOUCH, None
    for i, j in sorted(cuts, key=lambda q: -(s["scl"][0] - q[0]) * (s["scl"][1] - q[1])):
        for ends in {(i, 0, j, 0), (i, 0, 0, j), (0, i, j, 0), (0, i, 0, j)}:
            g = box(s, ends)
            far = min(q.distance(g) for q in lines)
            if far > best[0]:
                c = g.centroid
                best = far, {**s, "pos": [round(c.x, 3), round(c.y, 3), s["pos"][2]], "scl": [round(s["scl"][0] - i, 2), round(s["scl"][1] - j, 2), s["scl"][2]]}
            if far >= FREE:
                return best[1]
    return best[1]


def main(root, dry=False):
    path = f"{root}/city.sites.json"
    with open(path) as f:
        sites = json.load(f)
    cars = Traffic(list(ai_roads(root)))
    out, cut, gone = [], 0, []
    for s in sites["parkingSpots"]:
        near = [cars.lines[k] for k in cars.near(s)]
        t = smaller(s, near) if near else s
        cut += bool(near and t)
        if t:
            out.append(t)
        else:
            gone.append(f"  ({s['pos'][0]:.1f}, {s['pos'][1]:.1f}) {s['name']}")
    print(f"parking: {len(out)} spots, {cut} made smaller beside a lane, {len(gone)} left out because a lane runs through them")
    print("\n".join(gone), end="\n" if gone else "")
    if not dry:
        with open(f"{path}.tmp", "w") as f:
            json.dump({**sites, "parkingSpots": out}, f, indent=1)
        os.replace(f"{path}.tmp", path)


if __name__ == "__main__":
    a = [v for v in sys.argv[1:] if not v.startswith("--")]
    main(a[0] if a else sys.exit(__doc__), "--dry" in sys.argv)
