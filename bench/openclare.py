#!/usr/bin/env python3
"""Black-box openclare reference lane (stdlib only, ctypes over the C API).

openclare (https://github.com/marcgardent/openclare, GPL-3.0-or-later) ships a
prebuilt C library with a documented interface (`include/openclare.h`,
release `openclare-capi-<ver>-<platform>.tar.gz`). This script calls that
library through the documented C ABI — nothing is vendored or linked; set
`$OPENCLARE` (or `--lib`) to the `libopenclare_capi.so`/`.dylib` path.

Usage:
  bench/openclare.py --input in.obj --output out.obj --quads 5000
      [--preset organic] [--settings "adaptivity = 0.5\n"] [--lib path]

Prints `quads N faces N verts N` to stdout and the engine's own
`key = value` report to stderr.
"""
import argparse
import array
import ctypes
import os
import sys


def load_obj(path):
    pos = array.array("f")
    tris = array.array("I")
    with open(path, "r", encoding="utf-8", errors="replace") as fp:
        for line in fp:
            if line.startswith("v "):
                p = line.split()
                pos.extend((float(p[1]), float(p[2]), float(p[3])))
            elif line.startswith("f "):
                idx = [int(t.split("/")[0]) for t in line.split()[1:]]
                if idx[0] < 0:
                    raise SystemExit("negative OBJ indices unsupported")
                for k in range(1, len(idx) - 1):
                    tris.extend((idx[0] - 1, idx[k] - 1, idx[k + 1] - 1))
    return pos, tris


def write_obj(path, pos, faces):
    with open(path, "w", encoding="utf-8") as fp:
        n = len(pos) // 3
        for i in range(n):
            fp.write(f"v {pos[3 * i]:.9g} {pos[3 * i + 1]:.9g} {pos[3 * i + 2]:.9g}\n")
        for f in faces:
            fp.write("f " + " ".join(str(i + 1) for i in f) + "\n")


def run(lib_path, input_path, output_path, quads, preset="organic", settings=""):
    """Remesh `input_path` with the openclare C library at `lib_path`."""
    lib = ctypes.CDLL(lib_path)
    P = ctypes.c_void_p
    S = ctypes.c_size_t
    text = ctypes.c_char_p
    lib.openclare_version.restype = text
    lib.openclare_remesh.restype = P
    lib.openclare_remesh.argtypes = [
        P, S, P, S, P, S, P, P, P, S,
        P, P, P, S, P, P, S, text, text,
        ctypes.c_void_p, P,
    ]
    for name in ("vertex", "face", "corner"):
        f = getattr(lib, f"openclare_result_{name}_count")
        f.restype, f.argtypes = S, [P]
    lib.openclare_result_ok.restype = ctypes.c_int32
    lib.openclare_result_ok.argtypes = [P]
    lib.openclare_result_error.restype = text
    lib.openclare_result_error.argtypes = [P]
    lib.openclare_result_report.restype = text
    lib.openclare_result_report.argtypes = [P]
    lib.openclare_result_copy_positions.restype = None
    lib.openclare_result_copy_positions.argtypes = [P, P]
    lib.openclare_result_copy_faces.restype = None
    lib.openclare_result_copy_faces.argtypes = [P, P, P]
    lib.openclare_result_free.restype = None
    lib.openclare_result_free.argtypes = [P]

    pos, tris = load_obj(input_path)
    nv, nt = len(pos) // 3, len(tris) // 3
    settings = f"quads = {quads}\n" + (settings or "")
    if not settings.endswith("\n"):
        settings += "\n"

    res = lib.openclare_remesh(
        ctypes.cast(pos.buffer_info()[0], P), nv,
        ctypes.cast(tris.buffer_info()[0], P), nt,
        None, 0, None, None, None, 0, None, None, None, 0, None, None, 0,
        preset.encode() if preset else None,
        settings.encode(),
        None, None)
    if not lib.openclare_result_ok(res):
        err = lib.openclare_result_error(res).decode()
        lib.openclare_result_free(res)
        raise RuntimeError("openclare: " + err)

    nv_out = lib.openclare_result_vertex_count(res)
    nf = lib.openclare_result_face_count(res)
    nc = lib.openclare_result_corner_count(res)
    outp = array.array("f", bytes(12 * nv_out))
    sizes = (ctypes.c_uint32 * nf)()
    corners = (ctypes.c_uint32 * nc)()
    lib.openclare_result_copy_positions(res, ctypes.cast(outp.buffer_info()[0], P))
    lib.openclare_result_copy_faces(res, sizes, corners)
    faces, k = [], 0
    for i in range(nf):
        s = sizes[i]
        faces.append(list(corners[k:k + s]))
        k += s
    report = lib.openclare_result_report(res).decode()
    lib.openclare_result_free(res)
    write_obj(output_path, outp, faces)
    sys.stderr.write(report)
    return sum(1 for f in faces if len(f) == 4), len(faces), nv_out


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--input", required=True)
    ap.add_argument("--output", required=True)
    ap.add_argument("--quads", type=int, required=True)
    ap.add_argument("--lib", default=os.environ.get("OPENCLARE", ""))
    ap.add_argument("--preset", default="organic")
    ap.add_argument("--settings", default="")
    a = ap.parse_args()
    if not a.lib or not os.path.exists(a.lib):
        sys.exit("set $OPENCLARE or --lib to libopenclare_capi.so")
    q, f, v = run(a.lib, a.input, a.output, a.quads, a.preset, a.settings)
    print(f"quads {q} faces {f} verts {v}")


if __name__ == "__main__":
    main()
