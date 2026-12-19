#!/usr/bin/env python3
"""Extract angle-detected hard-edge polylines from an OBJ as a `--features` file.

Usage:
  python3 bench/angle_features.py IN.obj OUT_features.txt [--angle 30]

An edge is "sharp" when the dihedral angle between its two incident faces is
at least `--angle` degrees (default 30, matching openclare's organic preset).
Chains of sharp edges are joined into polylines (longest first) and written
as `x y z` points, one per line, blank lines between polylines — the same
format `--features`/`--guides` take.
"""
import argparse
import math
import sys
from collections import defaultdict


def load_obj(path):
    verts, faces = [], []
    with open(path, "r", encoding="utf-8", errors="replace") as fp:
        for line in fp:
            if line.startswith("v "):
                p = line.split()
                verts.append((float(p[1]), float(p[2]), float(p[3])))
            elif line.startswith("f "):
                faces.append([int(t.split("/")[0]) - 1 for t in line.split()[1:]])
    return verts, faces


def sub(a, b):
    return (a[0] - b[0], a[1] - b[1], a[2] - b[2])


def cross(a, b):
    return (a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0])


def dot(a, b):
    return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]


def norm(a):
    return math.sqrt(dot(a, a)) or 1.0


def face_normal(verts, f):
    a, b, c = verts[f[0]], verts[f[1]], verts[f[2]]
    return cross(sub(b, a), sub(c, a))


def sharp_edges(verts, faces, angle_deg):
    cos_thresh = math.cos(math.radians(angle_deg))
    edge_faces = defaultdict(list)
    for fi, f in enumerate(faces):
        for i in range(len(f)):
            a, b = f[i], f[(i + 1) % len(f)]
            edge_faces[(min(a, b), max(a, b))].append(fi)
    sharp = []
    for (a, b), fl in edge_faces.items():
        if len(fl) != 2:
            continue  # boundary edges are not "hard edges" for this purpose
        n0, n1 = face_normal(verts, faces[fl[0]]), face_normal(verts, faces[fl[1]])
        c = dot(n0, n1) / (norm(n0) * norm(n1))
        if c < cos_thresh:
            sharp.append((a, b))
    return sharp


def chains(sharp):
    adj = defaultdict(list)
    for a, b in sharp:
        adj[a].append(b)
        adj[b].append(a)
    used = set()
    out = []
    for start in sorted(adj):
        for nb in adj[start]:
            key = (min(start, nb), max(start, nb))
            if key in used:
                continue
            chain = [start, nb]
            used.add(key)
            cur = nb
            while True:
                nxt = None
                for c in adj[cur]:
                    k = (min(cur, c), max(cur, c))
                    if k not in used:
                        nxt = c
                        break
                if nxt is None:
                    break
                used.add((min(cur, nxt), max(cur, nxt)))
                chain.append(nxt)
                cur = nxt
            out.append(chain)
    out.sort(key=len, reverse=True)
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("input")
    ap.add_argument("output")
    ap.add_argument("--angle", type=float, default=30.0)
    a = ap.parse_args()
    verts, faces = load_obj(a.input)
    sh = sharp_edges(verts, faces, a.angle)
    ch = chains(sh)
    with open(a.output, "w", encoding="utf-8") as fp:
        for c in ch:
            for vi in c:
                x, y, z = verts[vi]
                fp.write(f"{x:.9g} {y:.9g} {z:.9g}\n")
            fp.write("\n")
    print(f"{len(sh)} sharp edges -> {len(ch)} chains", file=sys.stderr)


if __name__ == "__main__":
    main()
