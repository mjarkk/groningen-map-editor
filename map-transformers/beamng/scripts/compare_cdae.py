#!/usr/bin/env python3
"""Do the compiled models (.cdae) of the transformer look like those the game writes itself? Run it after an update of the game, and after a change in src/cdae.rs.

usage: scripts/compare_cdae.py [level folder, default build/groningen]        about 20 s
Takes the models that the game compiled into its user folder (BEAMNG_USER), notes for each a list of facts (sizes, order, winding, tangents, bounds, kinds of numbers),
and reports every fact of our models that none of the game's has. Exit code 1 when there is one.
"fault: another version" for all of the game's files means that the format changed: see https://documentation.beamng.com/modding/file_formats/cdae/"""
import collections
import concurrent.futures as cf
import glob
import itertools
import os
import random
import struct
import sys

import numpy as np

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
USER = os.environ.get("BEAMNG_USER") or os.path.expanduser("~/.var/app/com.valvesoftware.Steam/.local/share/BeamNG/BeamNG.drive/current")
VERSION, SAMPLE = 31, 400


class Msgpack:
    def __init__(self, data):
        self.data, self.at = data, 0

    def number(self, form):
        v = struct.unpack_from(">" + form, self.data, self.at)[0]
        self.at += struct.calcsize(form)
        return v

    def raw(self, n):
        self.at += n
        return self.data[self.at - n:self.at]

    def kind(self):
        k = self.data[self.at]
        return "whole" if k < 0x80 or k >= 0xcc and not 0xd9 <= k < 0xe0 else "fraction" if k in (0xca, 0xcb) else "other"

    def next(self):
        k = self.number("B")
        if k < 0x80 or k >= 0xe0:
            return k if k < 0x80 else k - 256
        if k < 0x90:
            return {self.next(): self.next() for _ in range(k & 15)}
        if k < 0xa0:
            return [self.next() for _ in range(k & 15)]
        if k < 0xc0:
            return self.raw(k & 31).decode("utf8", "replace")
        if k in (0xc2, 0xc3):
            return k == 0xc3
        forms = {0xca: "f", 0xcb: "d", 0xcc: "B", 0xcd: "H", 0xce: "I", 0xcf: "Q", 0xd0: "b", 0xd1: "h", 0xd2: "i", 0xd3: "q"}
        if k in forms:
            return self.number(forms[k])
        if k in (0xc4, 0xc5, 0xc6):
            return self.raw(self.number("BHI"[k - 0xc4]))
        if k in (0xd9, 0xda):
            return self.raw(self.number("BH"[k - 0xd9])).decode("utf8", "replace")
        if k == 0xdc:
            return [self.next() for _ in range(self.number("H"))]
        raise ValueError(f"unknown value {k:#x}")

    def vector(self, form="u1"):
        count, size, data = self.next(), self.next(), self.next()
        if len(data) != count * size:
            raise ValueError(f"{count} of {size} bytes are not {len(data)}")
        return count, size, np.frombuffer(data, form)


def mostly(yes, no):
    """True or False when three quarters agree, else None: leaves have normals that point up on both sides."""
    return True if yes > 3 * no else False if no > 3 * yes else None


def mesh(r, F, sums):
    """Facts of one mesh; False for an empty one."""
    kind = r.next()
    F["kinds of meshes"].add(kind)
    if kind == 4:
        return False
    if kind != 0:
        raise ValueError(f"mesh of kind {kind}")
    F["head of a mesh"].add((r.next(), r.next(), r.next()))
    box, _, _ = r.next(), r.next(), r.next()
    pos, uv, uv2, colour, normal, encoded, draws, index, tangent = (r.vector(f) for f in ("<f4", "<f4", "u1", "u1", "<f4", "u1", "<u4", "<u4", "<f4"))
    F["sizes in a mesh"].add(tuple(v[1] for v in (pos, uv, uv2, colour, normal, encoded, draws, index, tangent)))
    n = pos[0]
    F["one of each per vertex"].add((uv[0] == n, normal[0] == n, tangent[0] == n, encoded[0]))
    F["tail of a mesh"].add((r.next() == n, r.next()))
    if not n:
        return True
    P, U, N, T, D, I = pos[2].reshape(-1, 3), uv[2].reshape(-1, 2), normal[2].reshape(-1, 3), tangent[2].reshape(-1, 4), draws[2].reshape(-1, 3), index[2]
    F["primitives"] |= {int(d) >> 28 for d in D[:, 2]}
    sums["materials"] |= {int(d) & 0xfffffff for d in D[:, 2]}
    F["at most 65535 vertices"].add(n <= 65535)
    F["indices exist"].add(bool(I.max(initial=0) < n))
    F["draws follow each other"].add(bool(D[:, 1].sum() == len(I) and (D[1:, 0] == np.cumsum(D[:, 1])[:-1]).all()))
    near = max(1e-3, 1e-3 * float(np.abs(P).max()))
    F["box fits"].add(bool((np.abs(P.min(0) - box[:3]) < near).all() and (np.abs(P.max(0) - box[3:]) < near).all()))
    t = I[:len(I) // 3 * 3].reshape(-1, 3)
    t = t[::max(1, len(t) // 300)]
    if (N == N[0]).all():  # what only cars hit has no real normals
        return True
    a, b, c = (P[t[:, k]] for k in range(3))
    side = (np.cross(b - a, c - a) * N[t].mean(1)).sum(1)
    sums["clockwise"] += [(side < 0).sum(), (side > 0).sum()]
    ub, uc = U[t[:, 1]] - U[t[:, 0]], U[t[:, 2]] - U[t[:, 0]]
    det = ub[:, 0] * uc[:, 1] - uc[:, 0] * ub[:, 1]
    ok = np.abs(det) > 1e-9
    e, f, det, ub, uc, own, up = (b - a)[ok], (c - a)[ok], det[ok, None], ub[ok], uc[ok], T[t[:, 0]][ok], N[t[:, 0]][ok]
    along_u, along_v = (e * uc[:, 1:] - f * ub[:, 1:]) / det, (f * ub[:, :1] - e * uc[:, :1]) / det
    u = (own[:, :3] * along_u).sum(1)
    v = (np.cross(up, own[:, :3]) * own[:, 3:] * along_v).sum(1)
    sums["tangent along U"] += [(u > 0).sum(), (u < 0).sum()]
    sums["third axis along V"] += [(v > 0).sum(), (v < 0).sum()]
    return True


def facts(path):
    """{name of a fact: what this file has}"""
    F = collections.defaultdict(set)
    try:
        with open(path, "rb") as f:
            data = f.read()
        word, size = struct.unpack("<II", data[:8])
        if word & 0xffff != VERSION:
            raise ValueError("another version")
        F["version"].add(word)
        head, r = Msgpack(data[8:8 + size]).next(), Msgpack(data[8 + size:])
        if head["compression"]:
            return None
        F["header"].add(tuple(head))
        F["size of the body"].add(head["bodysize"] == len(r.data))
        smallest, at, radius, _, middle, box = (r.next() for _ in range(6))
        half = np.linalg.norm(np.array(box[3:]) - middle)
        F["radius is half the diagonal"].add(bool(abs(radius - half) < 1e-2 * max(half, 1)))
        nodes, objects = (r.vector("<i4")[2].reshape(-1, n) for n in (5, 6))
        lists = [r.vector() for _ in range(16)]
        F["sizes of the lists"].add(tuple(v[1] for v in lists))
        F["lists that stay empty"].add(tuple(v[0] for v in lists[6:14]))
        F["one of each per node"].add((lists[4][0] == len(nodes), lists[5][0] == len(nodes)))
        F["parents come first"].add(all(n[1] < i for i, n in enumerate(nodes)))
        F["nodes exist"].add(all(-1 <= o[3] < len(nodes) for o in objects))
        details = r.vector("<u4")[2].reshape(-1, 13)
        sizes = np.frombuffer(details.tobytes(), "<f4").reshape(-1, 13)
        F["details fall"].add(bool((np.diff(sizes[:, 3]) <= 0).all()))
        F["smallest detail"].add((smallest in sizes[:, 3], at < len(details)))
        F["rest of a detail"] |= {(float(s[4]), float(s[5]), *map(int, d[7:])) for s, d in zip(sizes, details)}
        for _ in range(r.next()):
            r.next()
        count = r.next()
        F["meshes per object"].add(count == objects[:, 1].sum())
        sums = {"materials": set(), **{k: np.zeros(2, int) for k in ("clockwise", "tangent along U", "third axis along V")}}
        for _ in range(count):
            mesh(r, F, sums)
        F["moves"].add(r.next())
        materials = r.next()
        F["materials exist"].add(max(sums.pop("materials"), default=0) < max(materials, 1))
        for k, (yes, no) in sums.items():
            F[k].add(mostly(yes, no))
        for i in range(materials):
            F["name of a material is empty"].add(r.next() == "")
            F["flags of a material"].add(r.next())
            F["number of a material"].add(r.next() == i)
            for k in range(4):
                F[f"value {k} of a material"].add((r.kind(), r.next()))
        F["bytes left"].add(len(r.data) - r.at)
    except (ValueError, KeyError, IndexError, struct.error) as e:
        F["fault"].add(str(e)[:80])
    return {k: set(v) for k, v in F.items()}


def main():
    level = sys.argv[1] if len(sys.argv) > 1 else f"{ROOT}/build/groningen"
    game = list(itertools.islice(glob.iglob(f"{USER}/temp/**/*.cdae", recursive=True), SAMPLE))
    ours = []
    for kind in ("near", "far", "solid", "props", "units"):
        found = sorted(glob.glob(f"{level}/art/map/{kind}/*.cdae"))
        ours += random.Random(1).sample(found, min(120, len(found)))
    if not game or not ours:
        sys.exit(f"nothing to compare: {len(game)} models of the game, {len(ours)} of ours")
    with cf.ProcessPoolExecutor(8) as pool:
        theirs, own = ([f for f in pool.map(facts, files, chunksize=8)] for files in (game, ours))
    known = collections.defaultdict(set)
    for f in filter(None, theirs):
        for k, v in f.items():
            known[k] |= v
    strange = collections.defaultdict(list)
    for path, f in zip(ours, own):
        for k, v in (f or {"compressed": {True}}).items():
            for x in v - known[k] - {None}:
                strange[k, str(x)[:90]].append(path)
    for (k, x), files in sorted(strange.items()):
        print(f"ERROR {k}: {x}, which no model of the game has; {len(files)} of ours, e.g. {os.path.relpath(files[0], level)}; the game: {str(sorted(known[k], key=str))[:120]}")
    print(f"{len(own)} of our models beside {len(theirs)} of the game: {len(known)} facts, {len(strange)} differences")
    sys.exit(1 if strange else 0)


if __name__ == "__main__":
    main()
