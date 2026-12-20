//! Automatic model-type chooser for the CLI: decides whether an input mesh
//! is a hard-surface prop (flat panels joined at creases, with thin bevel
//! strips) or not (an organic sculpt, or a uniformly tessellated CAD part),
//! from two measurable input statistics.
//!
//! 1. `planar_vertex_share`: share of vertices whose incident faces are all
//!    coplanar within `PLANAR_SPREAD_DEGREES` (the largest dihedral between
//!    any two faces at the vertex is below the threshold). A hard-surface
//!    prop is a union of large flat facets, so most of its vertices sit
//!    inside a facet; an organic sculpt is curved, so almost none do.
//! 2. `triangle_area_cv`: coefficient of variation of triangle area. A
//!    hard-surface prop is big panels plus thin bevel strips and ribs, so
//!    its triangle areas span orders of magnitude; a CAD part tessellated
//!    uniformly (fandisk) or a regular box has near-equal triangles.
//!
//! Measured on the 20-case artist bench (`bench/artist`, 2026-12-19, dense
//! inputs) plus the gate models:
//!   - hard-surface props: planar 0.400-0.814 (sword 0.400 ... anvil 0.814),
//!     area CV 0.61-5.77 (cauldron 0.61, barrel 1.81, key 3.06, axe 3.32,
//!     anvil 5.74, sword 5.77) — all 6 pass both clauses;
//!   - organic cases: planar 0.000-0.100 (skull_planar 0.100 is the max;
//!     the 3 full bodies 0.004-0.005) — all fail clause 1;
//!   - `fandisk.obj` (CAD, gate model): planar 0.611, area CV 0.31 — fails
//!     clause 2 (and WR 3.0 regresses it: 5000-deform volume loss 33.38 ->
//!     34.12, so it stays on the organic path);
//!   - the regular box fixture: planar 0.762, area CV 0.00 — fails clause 2.
//!
//! Thresholds `HARD_SURFACE_PLANAR_VERTEX_SHARE` = 0.25 and
//! `HARD_SURFACE_AREA_CV` = 0.45 sit in those gaps. The chooser only
//! decides the CLI's working-refinement default (3.0 for hard-surface, 2.0
//! otherwise); it never overrides an explicit `--working-refinement` or
//! `--model-type`.
use crate::vector3::Vector3;

/// Largest dihedral angle (degrees) between two faces at a vertex for the
/// vertex to count as "planar" (inside a facet, not on a crease).
pub const PLANAR_SPREAD_DEGREES: f64 = 2.0;

/// Share of planar vertices at or above which the input is treated as
/// hard-surface (with the area-variation clause too). Chosen in the gap
/// between the artist bench's organic maximum (0.100) and hard-surface
/// minimum (0.400).
pub const HARD_SURFACE_PLANAR_VERTEX_SHARE: f64 = 0.25;

/// Minimum coefficient of variation of triangle area for a planar-faceted
/// input to count as a hard-surface prop (panels plus thin bevel strips).
/// In the gap between uniformly tessellated CAD (`fandisk.obj` 0.31, box
/// fixture 0.00) and the artist hard-surface props (0.61-5.77).
pub const HARD_SURFACE_AREA_CV: f64 = 0.45;

/// The chooser's verdict together with the statistic behind it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelTypeGuess {
    /// `true` when the mesh looks hard-surface.
    pub hardsurface: bool,
    /// Share of interior vertices (two or more incident faces) whose
    /// incident faces are all coplanar within [`PLANAR_SPREAD_DEGREES`] (0
    /// when there are no interior vertices).
    pub planar_vertex_share: f64,
    /// Coefficient of variation of triangle area (0 for one face or none).
    pub triangle_area_cv: f64,
    /// The planar-share threshold the verdict was compared against.
    pub threshold: f64,
}

/// Classify an input mesh as hard-surface or organic from its
/// planar-vertex share and triangle-area variation (both clauses must
/// hold). Deterministic, order-independent: every incident-face pair at a
/// vertex is compared with the angle threshold.
///
/// Degenerate inputs: no vertices -> share 0 (organic); faces with zero-area
/// normals are skipped in the pairwise check and in the area statistics so
/// they never inflate the planar share nor force a crease; boundary and
/// isolated vertices (fewer than two valid incident faces) have no crease to
/// judge and are left out of both sides of the share (the denominator is the
/// interior vertex count), so a vertex-poor stray triangle can't tip it.
#[must_use]
pub fn guess_model_type(vertices: &[Vector3], triangles: &[Vec<usize>]) -> ModelTypeGuess {
    let nv = vertices.len();
    let none = ModelTypeGuess {
        hardsurface: false,
        planar_vertex_share: 0.0,
        triangle_area_cv: 0.0,
        threshold: HARD_SURFACE_PLANAR_VERTEX_SHARE,
    };
    if nv == 0 || triangles.is_empty() {
        return none;
    }

    // Unit face normals (None for degenerate/out-of-range faces) and the
    // triangle-area moments for the variation clause.
    let mut face_normals: Vec<Option<Vector3>> = Vec::with_capacity(triangles.len());
    let mut area_sum = 0.0f64;
    let mut area_sq_sum = 0.0f64;
    let mut area_count = 0usize;
    for t in triangles {
        let n = if t.len() >= 3 && t[0] < nv && t[1] < nv && t[2] < nv {
            let e1 = vertices[t[1]] - vertices[t[0]];
            let e2 = vertices[t[2]] - vertices[t[0]];
            let n = Vector3::cross_product(&e1, &e2);
            let len = n.length();
            if len > 0.0 && len.is_finite() {
                let area = 0.5 * len;
                area_sum += area;
                area_sq_sum += area * area;
                area_count += 1;
                Some(Vector3::new(n.x() / len, n.y() / len, n.z() / len))
            } else {
                None
            }
        } else {
            None
        };
        face_normals.push(n);
    }
    let triangle_area_cv = if area_count >= 2 && area_sum > 0.0 {
        let mean = area_sum / area_count as f64;
        let var = (area_sq_sum / area_count as f64 - mean * mean).max(0.0);
        var.sqrt() / mean
    } else {
        0.0
    };

    // Incident face list per vertex (triangle order: deterministic).
    let mut incident: Vec<Vec<usize>> = vec![Vec::new(); nv];
    for (fi, t) in triangles.iter().enumerate() {
        if face_normals[fi].is_none() {
            continue;
        }
        for &v in t.iter() {
            if v < nv {
                incident[v].push(fi);
            }
        }
    }

    let cos_threshold = PLANAR_SPREAD_DEGREES.to_radians().cos();
    let mut planar = 0usize;
    let mut interior = 0usize;
    for faces in incident.iter() {
        if faces.len() < 2 {
            // Boundary / isolated vertex: no crease to judge, not counted
            // (counting it as planar would let a stray triangle tip the
            // share on a vertex-poor soup).
            continue;
        }
        interior += 1;
        let mut all_coplanar = true;
        'outer: for i in 0..faces.len() {
            let ni = face_normals[faces[i]].unwrap();
            for j in (i + 1)..faces.len() {
                let nj = face_normals[faces[j]].unwrap();
                let dot = (ni.x() * nj.x() + ni.y() * nj.y() + ni.z() * nj.z()).clamp(-1.0, 1.0);
                if dot < cos_threshold {
                    all_coplanar = false;
                    break 'outer;
                }
            }
        }
        if all_coplanar {
            planar += 1;
        }
    }

    let share = if interior == 0 {
        0.0
    } else {
        planar as f64 / interior as f64
    };
    ModelTypeGuess {
        hardsurface: share >= HARD_SURFACE_PLANAR_VERTEX_SHARE
            && triangle_area_cv >= HARD_SURFACE_AREA_CV,
        planar_vertex_share: share,
        triangle_area_cv,
        threshold: HARD_SURFACE_PLANAR_VERTEX_SHARE,
    }
}

#[cfg(test)]
mod guess_tests {
    use super::*;

    /// Uniform n x n grid with z displaced by `z_at`.
    fn grid(n: usize, z_at: impl Fn(f64, f64) -> f64) -> (Vec<Vector3>, Vec<Vec<usize>>) {
        let mut v = Vec::new();
        for j in 0..=n {
            for i in 0..=n {
                let (i, j) = (i as f64, j as f64);
                v.push(Vector3::new(i, j, z_at(i, j)));
            }
        }
        let mut t = Vec::new();
        for j in 0..n {
            for i in 0..n {
                let a = j * (n + 1) + i;
                t.push(vec![a, a + 1, a + n + 2]);
                t.push(vec![a, a + n + 2, a + n + 1]);
            }
        }
        (v, t)
    }

    /// A hard-surface-looking prop: one big flat panel triangulated coarsely
    /// and one long thin bevel strip (narrow quads) buckled along a 90-degree
    /// crease — planar facets, but triangle areas spanning two orders of
    /// magnitude.
    fn panel_and_bevel() -> (Vec<Vector3>, Vec<Vec<usize>>) {
        let mut v = Vec::new();
        let mut t = Vec::new();
        // Big panel: 2 x 2 quads over [0,10] x [0,10] (coarse => large tris).
        for j in 0..=2 {
            for i in 0..=2 {
                v.push(Vector3::new(i as f64 * 5.0, j as f64 * 5.0, 0.0));
            }
        }
        for j in 0..2usize {
            for i in 0..2usize {
                let a = j * 3 + i;
                t.push(vec![a, a + 1, a + 4]);
                t.push(vec![a, a + 4, a + 3]);
            }
        }
        // Thin bevel strip along y = 10, bent 90 degrees up: 2 rows of 20
        // very narrow quads (z = 0 -> 0.1), so its triangles are tiny.
        let base = v.len();
        let n = 20usize;
        for i in 0..=n {
            v.push(Vector3::new(i as f64 * 0.5, 10.0, 0.0));
            v.push(Vector3::new(i as f64 * 0.5, 10.0, 0.1));
        }
        for i in 0..n {
            let a = base + 2 * i;
            let b = a + 1;
            let c = a + 3;
            let d = a + 2;
            t.push(vec![a, d, c]);
            t.push(vec![a, c, b]);
        }
        (v, t)
    }

    #[test]
    fn panel_and_bevel_prop_is_hardsurface() {
        let (v, t) = panel_and_bevel();
        let g = guess_model_type(&v, &t);
        assert!(
            g.planar_vertex_share >= HARD_SURFACE_PLANAR_VERTEX_SHARE,
            "{g:?}"
        );
        assert!(g.triangle_area_cv >= HARD_SURFACE_AREA_CV, "{g:?}");
        assert!(g.hardsurface, "{g:?}");
    }

    #[test]
    fn uniform_planar_tessellation_is_not_hardsurface() {
        // A uniformly tessellated flat grid and a regular box are planar but
        // have equal triangle areas: clause 2 keeps them off the hard-surface
        // default (CAD parts and plain boxes: the gate's fandisk.obj scores
        // planar 0.611 with area CV 0.31, and WR 3.0 regresses its deform).
        let (v, t) = grid(8, |_, _| 0.0);
        let flat = guess_model_type(&v, &t);
        assert!(flat.planar_vertex_share > 0.99, "{flat:?}");
        assert!(flat.triangle_area_cv < HARD_SURFACE_AREA_CV, "{flat:?}");
        assert!(!flat.hardsurface, "{flat:?}");
    }

    #[test]
    fn curved_grid_is_organic() {
        let (vc, tc) = grid(8, |i, j| 0.1 * i.sin() * j.cos());
        let curved = guess_model_type(&vc, &tc);
        assert!(!curved.hardsurface, "{curved:?}");
        assert!(
            curved.planar_vertex_share < 0.2,
            "curved grid is not planar: {curved:?}"
        );
    }

    #[test]
    fn octahedron_is_organic() {
        let ov = vec![
            Vector3::new(1.0, 0.0, 0.0),
            Vector3::new(-1.0, 0.0, 0.0),
            Vector3::new(0.0, 1.0, 0.0),
            Vector3::new(0.0, -1.0, 0.0),
            Vector3::new(0.0, 0.0, 1.0),
            Vector3::new(0.0, 0.0, -1.0),
        ];
        let ot = vec![
            vec![0, 2, 4],
            vec![2, 1, 4],
            vec![1, 3, 4],
            vec![3, 0, 4],
            vec![2, 0, 5],
            vec![1, 2, 5],
            vec![3, 1, 5],
            vec![0, 3, 5],
        ];
        let o = guess_model_type(&ov, &ot);
        assert!(!o.hardsurface, "{o:?}");
        assert!(o.planar_vertex_share < 0.05, "{o:?}");
    }

    #[test]
    fn empty_input_is_organic() {
        let g = guess_model_type(&[], &[]);
        assert!(!g.hardsurface);
        assert_eq!(g.planar_vertex_share, 0.0);
        assert_eq!(g.triangle_area_cv, 0.0);
        assert_eq!(g.threshold, HARD_SURFACE_PLANAR_VERTEX_SHARE);
    }

    #[test]
    fn degenerates_do_not_panic() {
        let v = vec![
            Vector3::new(0.0, 6.0, 0.0),
            Vector3::new(1.0, 0.0, 0.0),
            Vector3::new(2.0, 0.0, 0.0),
        ];
        let t = vec![vec![0, 1, 2], vec![0, 2, 999], vec![0, 1]];
        let _ = guess_model_type(&v, &t);
    }
}
