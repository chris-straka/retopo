# PLAN: Active Engineering Roadmap

Active roadmap for `retopo` as a standalone, open-source multi-game quad remesher. See [docs/direction.md](docs/direction.md) for measured context and [docs/README.md](docs/README.md) for the full documentation map (historical build notes live in [docs/archive/todo-history.md](docs/archive/todo-history.md); Round 7/8 v2 opt-in engine changes and Blender hardening are logged in [docs/log.md](docs/log.md)).

## 1. Blender Extension & Pipeline Polish

- **Asset-pipeline guide helpers (G2/G3, optional):** one-click character GLB open/send integration, joint-suggested starting guide strokes from `--skeleton`, per-mesh guide keying, and `--density` brush adapter pass-through ([docs/archive/plan-guide-drawing.md](docs/archive/plan-guide-drawing.md); Object-Mode G1 surface stroke drawing, mirroring, preview, and `--guides` merging are complete).

## 2. CI & Cross-Platform Reliability

- **Keep macOS and Linux CI green:** keep `.github/workflows/development.yml` (`cargo fmt`, `cargo clippy`, `cargo test --locked --release`, Python unit tests, `bench/run.py --check bench/baseline.json`) and `.github/workflows/release.yml` (Linux compile + `bench/baseline-linux.json`, macOS tests + smoke + extension zip) reliable without silent skips; consider adding `blender/tests/test_unit.py` to CI.
- **Linux x86_64 test parity (optional):** address the ~11 Linux x86_64 test binaries that diverge on last-ulp `libm` / default NaN bits via ULP-tolerant oracles or Linux golden tiers ([AGENTS.md](AGENTS.md)).
- **Regression coverage:** expand `bench/creature/test_*.py`, `blender/tests/`, and Rust `w2_hardening` / `w4_determinism` / `cli_contract` checks whenever flags or edge-case guards change.

## 3. Core Solver, Projection & Constraint Realization

Remaining open defects (with the Round 7/8 watertight projection, hole closure, detached-part retention, and 75 s retry cap kept opt-in behind `AutoRemesher::set_v2_engine(true)` and `adaptive_working_refinement` kept as an opt-in library helper while the default CLI stays on `--working-refinement 2.0` with no wall-clock retry cap; [docs/log.md](docs/log.md), [docs/archive/review-2026-11-13.md](docs/archive/review-2026-11-13.md)), ordered by impact:

1. **Preserve thin features (horns, claws, spines, extremities):** reduce one-shot MILS rounding collapse and extremity starvation at modest budgets.
2. **Realize joint loops, hard-edge guide loops, layout symmetry, and local density:**
   - Pin joint rings via single shared integer isolines (`--guides` / `--skeleton`) rather than tangent-only cross-field steering ([docs/archive/research-2026-11-13.md](docs/archive/research-2026-11-13.md)).
   - Add angle-based automatic hard-edge guide loops alongside the completed `iso_remesh_kernel` feature-edge preservation ([docs/archive/exoside-gap.md](docs/archive/exoside-gap.md)).
   - Mirror the integer layout (half-mesh solve + mirror + weld) under `--symmetry` instead of position-only snapping.
   - Couple `--density` into cross-field singularity placement and scaling so localized asks realize cleanly without budget collapse.

## 4. Opt-In Patch-Layout Back End (`--backend patch`)

- Design and validate a clean-room Rust patch-layout back end (QGP / QuadWild / Bi-MDF flow quantization family) selectable via `--backend patch`, leaving the existing front end and default extractor intact ([docs/direction.md](docs/direction.md), [docs/archive/igm-validity-spike.md](docs/archive/igm-validity-spike.md)). The Round 7 `origin/agent/patch-backend` prototype overshot counts by 10.6x–21.6x and left open boundaries, so it stays off `main`.
- Support patch boundaries traced from singularities, skeleton joint loops, and user guide/feature strokes for guaranteed all-quad layouts, non-collapsing thin limbs, and tight worst-case surface fidelity.
- Gate every engine change on multi-seed `bench/noise.py` + `bench/score.py` spreads, `bench/deform.py`, and `bench/creature/gamebench.py` posed/blind checks.

## Pipeline review and work items

retopo (repo retopoforge, command retopo)

A Rust quad remesher (a fork of autoremesher) with a Blender add-on. No route uses it today: the owner parked it on 2026-11-18, and Blender's decimate cuts every monster (motion `tools/tripo_to_glb.py:210`, called by `tripo_rig.py`).

### Works today?

- Nothing on a game route calls it. It is an option only: meshkit `clean_copy.py --cut retopo` and `tools/genforge_adapter.py`.
- Tests: 50 Rust test files in `rust/core/tests` (diff, golden and timing tests) plus `rust/cli/tests/cli_contract.rs`. They are pinned on macOS arm64. About 11 test binaries fail on Linux from last-bit float differences (`AGENTS.md`).
- Last benchmark: Round 6, 2026-11-16, run on the benchmark worker (`docs/log.md:28-65`). The Mac regression gate (`bench/run.py --check bench/baseline.json` plus the deform baseline) was green on the Mac worker the same day. The audit could not find the artifacts and did not rerun them.
- The void "PARKED" docs and the two junk `.!*!tetra.glb` files are gone (f52536fd, b8d98b60). The working tree is clean.

### Its benchmark

- `bench/creature/gamebench.sh`: retopo against Blender decimate at 10,000 triangles on 5 generated creatures. Every cut gets the same reference weights. Scores: tears and the 0-100 bend score (`weights check` on each creature's range of motion), surface p95, open edges, and a blind pair at the game’s follow camera with a can't-tell control and a planted bad case.
- It can fail: the control and the planted case make a run invalid. The judge agreed 5 of 5 with tears and surface. But every race was lopsided (surface p95 is 11.6 times worse), so it has never been tested on a close race.
- Missing:
  - There is no held-out set. the remeshing brief asked for 3 or more held-out creatures, and none were picked.
  - Tears is calibrated on humans only (meshweights `docs/rig-score.md`, "Calibration").
  - The bench rigs an 18k cut and carries those weights to every cut. The route rigs the cut itself.
  - It renders one posed frame, not a run of frames.
  - The bench lives only on the benchmark worker (`gamebench.sh:10-30`).

### Where it falls short

From Round 6 (`docs/log.md:41-47`), on all 5 creatures:

- Holes: 497 and 687 open edges on creatures 1 and 5.
- Horns, spines and claws melt into blobs.
- One connected creature splits into islands, and retopo drops all but one.
- Stray vertices fly off the body as spikes.
- Creature 4 took 1,221 to 2,143 seconds. Decimate takes under 1 second.

Older evidence:

- On props, retopo moves the surface 0.3 to 11.6% (p95) and loses parts (`docs/direction.md`).
- On humans, its 30k cut scored outline 96.9% and colour 19.7, against decimate's 99.2% and 7.7 (meshkit `docs/log.md`, Turn 1).

### Can we beat Blender's decimate? (the owner's question)

**On looks at the game camera: no.** There is almost nothing left to win.

- Decimate's surface p95 is 0.10 to 0.19% of the creature's size, with 0 open edges. At the bench camera a creature is about 500 px tall, so that error is about one pixel.
- A full quad remesher is not worth more work for monsters. Quads help hand editing and subdivision, and the game uses neither. Retopo is 10 to 20 px off and slower by three orders of magnitude.

**On bending: maybe a little, and it is cheap to find out once.**

- Topology moves tears less than weights do. Creature 1 tears 10.9% on retopo's cut and 10.8% on decimate's, with the same weights.
- Still, decimate's sliver triangles sit at the joints. A decimate steered by a vertex group could put more triangles where the creature bends and fewer where it doesn't. Blender's Decimate modifier already takes `vertex_group` and `vertex_group_factor`, so the cutter is tens of lines.
- The weight map needs no machine learning:
  - Joints: vertices that mix two or more bones in the reference rig.
  - Thin, pointed parts (horns, claws, spines): a short inward ray, as `soft_parts.py` already does.
  - Faces the follow camera never sees over a clip get fewer triangles.
- My prior: tears improve on some creatures, and the blind judge says "can't tell" on most. Run it once with a stop rule.

**Computer vision: use images to judge, not to cut.**

- Silhouette and shading checks already exist in three places (retopo `bench/creature/silhouette.py` and `game_frame.py`, meshkit `clean_score.py` and `repaint_check.py`). What is missing is the comparison that matches play: the posed cut against the posed dense source, same weights, same clip frames, at the game camera.
- The payoff that is real is a budget finder: the smallest triangle count whose frames match the dense source. That matters for phones and crowds, not for the game on the Mac at 18k per monster.

**Would not pay off:**

- The six creature-remeshing faults in `docs/log.md`, the patch-layout back end, QuadWild-style rewrites.
- Machine-learning remeshers (MeshAnything is non-commercial), saliency networks, SAM part labels for the cut.
- Learned image metrics (LPIPS) for a difference of under a pixel.
- Tripo's Smart Low Poly costs credits. It is a rival only if the owner OKs a one-off.

### Code health

1. The bench is tied to the benchmark worker: `bench/creature/gamebench.sh:10-30` sources a machine-local environment file and reads a local weights binary and fixture set. The 5 creatures and the Round 6 outputs exist only there.
2. The scorer is hard-wired to two tools: `bench/creature/gamebench.py:198-206` and `:289-343` name `retopo` and `decimate`. A third cut means editing the scorer, which is exactly the edit a gate must forbid.
3. Docs and code disagree, and some stale docs are public:
   - `docs/direction.md` says creatures go through meshkit's clean copy. The route decimates the raw mesh (motion `tools/tripo_to_glb.py:210`).
   - `TODO.md:3-10` (607 lines) still describes Godot and an external-franchise look in a PUBLIC repo.
4. `opencode.json` at the root configures OpenCode and a Blender MCP. Muse and OpenCode jobs are off.
5. The Rust tests only gate on macOS arm64 (`AGENTS.md`, "Checks"), so fleet's Linux machines can't run the suite as a pass/fail. The engine itself is tidy: 2 `unwrap`/`expect` in `rust/cli/src/run.rs`.

### Other uses

- Making new base meshes for bodywrap, by hand with guides and symmetry. The first quadruped base for wolf-like enemies is the likely next use.
- One-off hard cases an artist will edit by hand.
- The stylised game is chunky toon with thick outlines. Outlines want closed shells and no slivers, which a weighted decimate serves as well as quads. Faces with shape keys are bodywrap's job, not a remesher's.

### Work items

- **retopo-1. Make the creature bench neutral, portable and a gate.**
  - Why: every item below is judged by it, and today it can only compare retopo with decimate on the benchmark worker.
  - What: `gamebench.py --tools A,B` with any cut from `cut.py`. Paths come from env with clear errors, without machine-specific defaults. Verdict JSON and an exit code. A self-comparison control. The held-out list is read from a file.
  - Gate: `python3 bench/creature/test_gamebench.py` passes, extended with: run invalid when the control or planted case fails; `decimate,decimate` gives a tie on every creature and no winner.
  - Who: Opus. Needs: none.
- **retopo-2. Freeze a held-out set before any run.**
  - Why: the dev 5 were looked at in six rounds.
  - What: at least 3 backlog creatures (one quadruped, one with horns or spines, one furred), prepared once through the route. Their sha256s go in the repo, their names don't.
  - Gate: the file exists, and `gamebench.py` refuses to run without it.
  - Who: Fable. Needs: retopo-1.
- **retopo-3. Posed game-camera image check.**
  - Why: the bench has no image check that matches play.
  - What: silhouette difference and shading difference of each cut against the dense source, both posed with the same weights, over 8 frames of a clip at the follow camera.
  - Gate: the planted 1,500-triangle cut scores worse than decimate on 5 of 5; decimate against itself scores 0.
  - Who: Opus. Needs: retopo-1.
- **retopo-4. Weighted decimate, one round with a stop rule.**
  - Why: this is the only cheap chance to beat decimate where it matters (bending).
  - What: `cut.py decimate-weighted`, using the weight map in "Can we beat Blender's decimate?" and the Decimate modifier's `vertex_group`.
  - Gate: on the bench, dev and held-out each measured on its own:
    - tears lower on at least 3 of 5 dev creatures and on most held-out creatures,
    - median surface p95 ratio at most 1.10,
    - 0 open edges wherever decimate has 0,
    - the blind run is valid, and the judge never picks plain decimate on a counted win.
  - Stop rule: one fix attempt. If it fails, log the numbers and stop.
  - Who: Opus. Needs: retopo-1, -2, -3.
- **retopo-5. Decide where cuts live.**
  - Why: decimate is written three times (motion `tripo_to_glb.py:210`, meshkit `clean_copy.py:358`, `bench/creature/cut.py`), and the bench sits in a parked repo.
  - What: one shared decimate. Move `bench/creature/` to meshkit.
  - Gate: a decision written in [tools handover](../../_tools/docs/archive/tools-handover.md).
  - Who: Fable. Needs: retopo-4's result.
- **retopo-6. Route hookup, only if retopo-4 passes.**
  - What: `tripo_rig.py` cuts in two passes: 60k cut, rig, map, cut to budget, then carry the weights with meshkit `carry_rig.py`. Per creature it picks plain or weighted by measured reasons and writes them in `report.json`.
  - Gate: the motion tool’s creature-route checks on the held-out creatures, plus retopo-4's gate rerun through the route.
  - Who: Opus. Needs: retopo-4, -5.
- **retopo-7. Budget finder.**
  - Why: same look for fewer triangles, for phones, crowds and the stylised game.
  - What: per creature, the smallest count whose retopo-3 difference sits within decimate's own noise.
  - Gate: at the found count, the blind pair against the 18k cut is "can't tell", with the control and planted case valid.
  - Who: Opus. Needs: retopo-3.
- **retopo-8. Parked-repo hygiene.**
  - What: delete `opencode.json`. Replace `TODO.md`'s owner-context header with one line saying the file is history. Fix `docs/direction.md`'s creature route line to match the code.
  - Gate: `grep -nE "Godot|clean copy" TODO.md docs/direction.md` prints nothing, the public docs pass the external name check, and `cd rust && cargo fmt --all --check` passes (no code changed).
  - Who: Carbon. Needs: none.
- **retopo-9. Interactive Blender click-to-fix & feedback loop (owner idea, 2026-11-29).**
  - Why: manual mode-switching (Weight Paint, Edit Mode Mark Sharp, Annotate, panel sliders) makes fixing a best-guess remesh tedious, and real cleanup fixes are lost instead of improving the engine.
  - What: non-destructive Blender modal mode in _RetopoForge_ keeping the HIGH source frozen underneath. After a best-guess remesh, the user clicks bad spots by symptom (`more_detail` -> local `--density` bump + nearby ridge `--features`, `sharp_ridge` -> geodesic `--features`, `flow_stroke` -> mirrored `--guides` stroke, `flag_bug` -> hole/spike/dropped-part repro) and batches a re-run (later local patch re-solve). Every click/retry writes a structured feedback bundle (source ref, 3D point, viewport shot, fault tag, constraint diff, before/after result, accepted/rejected) to seed regression fixtures and eventually calibrate a better automatic first guess.
  - Gate: headless Blender test verifies click-symptom translation into `--density`/`--features`/`--guides`, non-destructive source preservation across two rounds, valid feedback bundle JSON + screenshot output, and clean error on invalid input; usability judged in Blender on a real creature/sculpt. Note: hard-pinned loops and hole/spike fixes still depend on the core solver work in `retopo/PLAN.md`.
  - Who: Opus (gate/design), Neon (Blender plumbing). Needs: none for v1 click+log loop; core solver / patch-layout backend for pinned loops and watertightness.

### Name

Rename the GitHub repo `retopoforge` to `retopo`, so the folder, repo and command share one name. It is public, and the old name is the only one left.
