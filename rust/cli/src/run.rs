//! Run modes: single-file, `--lods`, and batch-directory.
//!
//! A single input without `--lods` takes the single path (stdout report
//! block plus an optional `--report` file). `--lods` and batch mode
//! share the multi path (one stdout line per rung, optional `--report`
//! file, `Failed files:` summary in batch). Exit 0 when every file
//! produced output, 1 otherwise. All text and exit codes are pinned by
//! the CLI contract goldens.

use crate::args::Config;
use crate::constraint_files::{
    Constraints, parse_density_file, parse_guides_file, parse_skeleton_file,
};
use crate::error::CliError;
use crate::error::os_reason;
use crate::format::g_format;
use crate::mesh_io::{
    LoadFailure, LoadedMesh, cpp_stem_ext, file_name_of, load_mesh, lod_output_path, report_loaded,
    save_mesh, warn_dropped_non_finite,
};
use crate::progress::{ProgressState, attach_progress};
use crate::report::{Report, print_rung_line};
use retopo_core::auto_remesher::{AutoRemesher, CoverageReport, ModelType};
use retopo_core::glb as glb_io;
use retopo_core::mesh_separator::MeshSeparator;
use retopo_core::vector3::Vector3;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
struct RungResult {
    ok: bool,
    quad_count: usize,
    non_quad_count: usize,
    vertex_count: usize,
    island_count: usize,
    failed_islands: usize,
    coverage_reports: Vec<CoverageReport>,
    elapsed_seconds: f64,
    error: String,
}

/// Coverage retry outcomes, reported like failed islands (same
/// unconditional `Warning:` channel; batch runs prefix the file name).
fn print_coverage_warnings(reports: &[CoverageReport], batch_name: Option<&str>) {
    let prefix = batch_name
        .map(|n| format!("FILE {n}: "))
        .unwrap_or_default();
    for r in reports {
        let side = if r.input_side {
            "input verts"
        } else {
            "working verts"
        };
        if r.recovered && r.finer_rerun > 0 {
            eprintln!(
                "retopo: warning: {prefix}island {} failed the coverage check ({} {side} uncovered); retries did not recover, a {}x denser re-run of the island did.",
                r.island_index, r.initial_uncovered, r.finer_rerun
            );
        } else if r.finer_rerun > 0 {
            eprintln!(
                "retopo: warning: {prefix}island {} failed the coverage check ({} {side} uncovered); no retry or denser re-run covered it, kept the {}x denser re-run (nearest the input).",
                r.island_index, r.initial_uncovered, r.finer_rerun
            );
        } else if r.recovered {
            eprintln!(
                "retopo: warning: {prefix}island {} failed the coverage check ({} {side} uncovered) and recovered on retry {} ({} verts uncovered).",
                r.island_index, r.initial_uncovered, r.retries_made, r.final_uncovered
            );
        } else if r.kept_attempt == 0 {
            eprintln!(
                "retopo: warning: {prefix}island {} failed the coverage check ({} {side} uncovered); retries did not recover, kept the original.",
                r.island_index, r.initial_uncovered
            );
        } else {
            eprintln!(
                "retopo: warning: {prefix}island {} failed the coverage check ({} {side} uncovered); retries did not recover, kept attempt {} (working-side cover; input side still short).",
                r.island_index, r.initial_uncovered, r.kept_attempt
            );
        }
    }
}

/// Plural-correct island-drop verb ("1 ... was", "2 ... were").
fn island_verb(count: usize) -> &'static str {
    if count == 1 { "was" } else { "were" }
}

/// Print the one-line close (`done: …`, stderr): per-output counts
/// plus wall time. Prints in default and verbose runs, never quiet.
fn print_close_line(quads: usize, non_quads: usize, verts: usize, elapsed: f64) {
    eprintln!("done: {quads} quads, {non_quads} non-quads, {verts} vertices in {elapsed:.2} s");
}

fn count_islands_without_output(
    islands: &[Vec<Vec<usize>>],
    input_vertices: &[Vector3],
    output_vertices: &[Vector3],
) -> usize {
    let mut failed = 0;
    for island in islands {
        let mut first = true;
        let (mut min_x, mut min_y, mut min_z) = (0.0, 0.0, 0.0);
        let (mut max_x, mut max_y, mut max_z) = (0.0, 0.0, 0.0);
        for face in island {
            for &index in face {
                let Some(v) = input_vertices.get(index) else {
                    continue;
                };
                if first {
                    min_x = v.x();
                    max_x = v.x();
                    min_y = v.y();
                    max_y = v.y();
                    min_z = v.z();
                    max_z = v.z();
                    first = false;
                } else {
                    if v.x() < min_x {
                        min_x = v.x();
                    }
                    if v.x() > max_x {
                        max_x = v.x();
                    }
                    if v.y() < min_y {
                        min_y = v.y();
                    }
                    if v.y() > max_y {
                        max_y = v.y();
                    }
                    if v.z() < min_z {
                        min_z = v.z();
                    }
                    if v.z() > max_z {
                        max_z = v.z();
                    }
                }
            }
        }
        if first {
            failed += 1;
            continue;
        }
        let dx = max_x - min_x;
        let dy = max_y - min_y;
        let dz = max_z - min_z;
        let pad = (dx * dx + dy * dy + dz * dz).sqrt() * 0.01 + 1e-6;
        let mut found = false;
        for v in output_vertices {
            if v.x() >= min_x - pad
                && v.x() <= max_x + pad
                && v.y() >= min_y - pad
                && v.y() <= max_y + pad
                && v.z() >= min_z - pad
                && v.z() <= max_z + pad
            {
                found = true;
                break;
            }
        }
        if !found {
            failed += 1;
        }
    }
    failed
}

/// Islands that produced no output: exact when the engine's per-island
/// quad counts align 1:1 with the input islands (a zero-output island
/// failed, whatever stage ate it), else the bbox heuristic.
fn dropped_island_count(
    engine_quad_counts: &[usize],
    islands: &[Vec<Vec<usize>>],
    input_vertices: &[Vector3],
    output_vertices: &[Vector3],
) -> usize {
    if engine_quad_counts.len() == islands.len() {
        return engine_quad_counts.iter().filter(|&&q| q == 0).count();
    }
    count_islands_without_output(islands, input_vertices, output_vertices)
}

/// A `--density` mask must cover exactly the loaded vertices (an absent
/// mask is fine). Returns the shared mismatch message (no prefix or
/// period: the callers report it in convention shape).
fn check_density_len(density: &[f64], vertices: usize) -> Result<(), String> {
    if !density.is_empty() && density.len() != vertices {
        return Err(format!(
            "--density file holds {} multipliers but the input has {} vertices (need exactly one per input vertex)",
            density.len(),
            vertices
        ));
    }
    Ok(())
}

/// Fold `--skeleton` into the density mask for one loaded mesh at one
/// target: the crease field is measured on the welded mesh the engine
/// sees (so it never has a count mismatch) against the nominal quad edge
/// of this target. Returns the mask to hand the engine.
fn density_with_skeleton(
    constraints: &Constraints,
    vertices: &[Vector3],
    triangles: &[Vec<usize>],
    target_quads: usize,
    verbose: bool,
) -> Vec<f64> {
    if constraints.skeleton.is_empty() {
        return constraints.density.clone();
    }
    let nominal = retopo_core::skeleton::nominal_edge_length(vertices, triangles, target_quads);
    let (field, asks) = retopo_core::skeleton::skeleton_density_field(
        vertices,
        triangles,
        &constraints.skeleton,
        nominal,
    );
    if verbose {
        eprintln!(
            "  skeleton: {} bones, {} sibling creases, nominal edge {nominal:.4}",
            constraints.skeleton.len(),
            asks.len()
        );
        for (crease, ask) in &asks {
            eprintln!(
                "  crease bone {}: depth {:.4}, wants edges >= {:.4}, density x{ask:.2}",
                crease.bone,
                crease.depth,
                crease.edge_length()
            );
        }
    }
    retopo_core::skeleton::combine_fields(&constraints.density, &field)
}

/// Apply the CLI configuration to a fresh remesher. `target_triangles`
/// is the precomputed `2 * target_quads` (kept at the call sites: the
/// single and multi paths cast from different integer types).
/// A second run when the first lands more than 8% off the quad target
/// (the engine's yield varies by shape: hard-surface pieces came in at
/// 0.7x to 2.5x of the target): the target is scaled by the miss and the
/// run repeated once; the closer of the two wins. `--no-exact-count`
/// keeps the first run. Returns the remesher that holds the result.
fn exact_count_second_budget(first_elapsed: Duration, total_budget: Duration) -> Option<Duration> {
    // If pass 1 already spent >= 75% of the total wall-clock budget, keep it
    // instead of starting another full-mesh solve that could bust the cap.
    if first_elapsed.saturating_mul(4) >= total_budget.saturating_mul(3) {
        return None;
    }
    Some(total_budget.saturating_sub(first_elapsed))
}

fn calibrated(
    first: AutoRemesher,
    config: &Config,
    target_quads: usize,
    rebuild: impl Fn(usize) -> AutoRemesher,
) -> AutoRemesher {
    calibrated_with_budget(first, Duration::ZERO, None, config, target_quads, rebuild)
}

fn calibrated_with_budget(
    first: AutoRemesher,
    first_elapsed: Duration,
    total_budget: Option<Duration>,
    config: &Config,
    target_quads: usize,
    rebuild: impl Fn(usize) -> AutoRemesher,
) -> AutoRemesher {
    let quads = |r: &AutoRemesher| r.remeshed_quads().len();
    let got = quads(&first);
    if config.exact_count_off || got == 0 || target_quads == 0 {
        return first;
    }
    let miss = got as f64 / target_quads as f64;
    if (miss - 1.0).abs() <= 0.08 {
        return first;
    }
    let second_budget = if let Some(total_budget) = total_budget {
        let Some(budget) = exact_count_second_budget(first_elapsed, total_budget) else {
            return first;
        };
        Some(budget)
    } else {
        None
    };
    let retarget = ((target_quads as f64) / miss).round().max(1.0) as usize;
    let mut second = rebuild(retarget);
    if let Some(second_budget) = second_budget {
        let capped = second
            .retry_budget()
            .map_or(second_budget, |b| b.min(second_budget));
        second.set_retry_budget(Some(capped));
    }
    if !second.remesh() || quads(&second) == 0 {
        return first;
    }
    // A second run that drops a part the first kept (an island with no
    // quads, or one more coverage shortfall) never wins on count alone:
    // the key's body vanished in the retargeted run of the artist bench.
    let dropped = |r: &AutoRemesher| {
        r.island_output_quad_counts()
            .iter()
            .filter(|&&q| q == 0)
            .count()
    };
    let short = |r: &AutoRemesher| r.coverage_reports().iter().filter(|c| !c.recovered).count();
    if dropped(&second) > dropped(&first) || short(&second) > short(&first) {
        return first;
    }
    let off = |q: usize| (q as f64 - target_quads as f64).abs();
    if off(quads(&second)) < off(got) {
        second
    } else {
        first
    }
}

/// The per-mesh model settings: `--model-type` (or the chooser's verdict
/// when it is `auto`) and the resulting `--working-refinement`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ResolvedModel {
    model_type: ModelType,
    working_refinement: f64,
    /// `true` when the model type came from the chooser, not the flag.
    auto: bool,
}

/// Resolve `--model-type auto` against the loaded mesh: the chooser
/// (`retopo_core::model_type_guess`) picks hard-surface when the share of
/// vertices whose incident faces are all coplanar within 2 degrees is at
/// least 0.25 and the triangle-area CV is at least 0.45 (artist-bench: hard
/// props planar 0.400-0.814, CV 0.61-5.77; organics planar at most 0.100;
/// the uniformly tessellated CAD gate model `fandisk.obj` is planar 0.611
/// but CV 0.31, so it stays organic). Hard-surface then defaults
/// `--working-refinement` to 3.0 (the finer working mesh keeps thin ribs,
/// blades and bevel strips from collapsing) unless `--working-refinement`
/// was given explicitly. An explicit `--model-type` or
/// `--working-refinement` always wins.
fn resolve_model(config: &Config, vertices: &[Vector3], triangles: &[Vec<usize>]) -> ResolvedModel {
    let (model_type, auto, share, area_cv, threshold) = match config.model_type {
        Some(t) => (t, false, 0.0, 0.0, 0.0),
        None => {
            let guess = retopo_core::model_type_guess::guess_model_type(vertices, triangles);
            (
                if guess.hardsurface {
                    ModelType::HardSurface
                } else {
                    ModelType::Organic
                },
                true,
                guess.planar_vertex_share,
                guess.triangle_area_cv,
                guess.threshold,
            )
        }
    };
    if config.verbose && auto {
        eprintln!(
            "  model-type auto: {} (planar vertex share {:.3} vs {:.2}, area CV {:.2} vs {:.2})",
            model_type_name(model_type),
            share,
            threshold,
            area_cv,
            retopo_core::model_type_guess::HARD_SURFACE_AREA_CV
        );
    }
    let working_refinement =
        if model_type == ModelType::HardSurface && !config.working_refinement_explicit {
            3.0
        } else {
            config.working_refinement
        };
    ResolvedModel {
        model_type,
        working_refinement,
        auto,
    }
}

fn configure_remesher(
    remesher: &mut AutoRemesher,
    config: &Config,
    resolved: &ResolvedModel,
    guides: Vec<Vec<Vector3>>,
    features: Vec<Vec<Vector3>>,
    density: &[f64],
    target_triangles: usize,
) {
    remesher.set_target_triangle_count(target_triangles);
    remesher.set_symmetry_enabled(config.symmetry.enabled());
    remesher.set_symmetry_plane(config.symmetry.plane());
    remesher.set_guide_polylines(guides);
    remesher.set_sharp_polylines(features);
    remesher.set_density_multipliers(density);
    remesher.set_dipoles(config.dipoles);
    remesher.set_working_refinement(resolved.working_refinement);
    remesher.set_fill_odd_faces(!config.keep_odd_faces);
    remesher.set_finer_rerun(!config.no_finer_rerun);
    if config.edge_scaling > 0.0 {
        remesher.set_scaling(config.edge_scaling);
    }
    remesher.set_model_type(resolved.model_type);
    remesher.set_gradient_adaptivity(config.adaptivity);
    remesher.set_anisotropy(config.anisotropy);
    remesher.set_sharp_edge_degrees(config.sharp_edge_degrees);
    remesher.set_smooth_normal_degrees(config.smooth_normal_degrees);
    remesher.set_compute_remeshed_uvs(config.emit_uvs);
    remesher.set_quiet(config.quiet);
    remesher.set_verbose(config.verbose);
}

fn count_quad_faces(faces: &[Vec<usize>]) -> (usize, usize) {
    let mut quad_count = 0usize;
    let mut non_quad_count = 0usize;
    for face in faces {
        if face.len() == 4 {
            quad_count += 1;
        } else {
            non_quad_count += 1;
        }
    }
    (quad_count, non_quad_count)
}

/// Remesh one loaded mesh at one target count and save it: the unit of
/// work in `--lods`/batch mode.
fn remesh_loaded_mesh(
    config: &Config,
    vertices: &[Vector3],
    triangles: &[Vec<usize>],
    constraints: &Constraints,
    target_quads: i64,
    output_path: &Path,
) -> RungResult {
    let mut result = RungResult::default();
    let start_time = Instant::now();

    if let Err(error) = check_density_len(&constraints.density, vertices.len()) {
        result.error = error;
        return result;
    }

    let positive_quads = target_quads.max(0) as usize;
    let resolved = resolve_model(config, vertices, triangles);
    let density = density_with_skeleton(
        constraints,
        vertices,
        triangles,
        positive_quads,
        config.verbose,
    );
    let mut remesher = AutoRemesher::new(vertices, triangles);
    configure_remesher(
        &mut remesher,
        config,
        &resolved,
        constraints.guides.clone(),
        constraints.features.clone(),
        &density,
        positive_quads.saturating_mul(2),
    );
    let progress_state = Mutex::new(ProgressState::default());
    if !config.quiet {
        attach_progress(&mut remesher, &progress_state);
    }

    if !remesher.remesh() {
        result.error = "remeshing produced no result".to_string();
        return result;
    }
    let remesher = calibrated(remesher, config, positive_quads, |t| {
        let mut r = AutoRemesher::new(vertices, triangles);
        configure_remesher(
            &mut r,
            config,
            &resolved,
            constraints.guides.clone(),
            constraints.features.clone(),
            &density,
            t.saturating_mul(2),
        );
        r
    });

    if config.verbose {
        for line in remesher.phase_report() {
            eprintln!("  {line}");
        }
    }

    let remeshed_vertices = remesher.remeshed_vertices();
    let remeshed_quads = remesher.remeshed_quads();

    (result.quad_count, result.non_quad_count) = count_quad_faces(remeshed_quads);
    result.vertex_count = remeshed_vertices.len();

    let mut input_islands: Vec<Vec<Vec<usize>>> = Vec::new();
    MeshSeparator::split_to_islands(triangles, &mut input_islands);
    result.island_count = input_islands.len();
    result.failed_islands = dropped_island_count(
        remesher.island_output_quad_counts(),
        &input_islands,
        vertices,
        remeshed_vertices,
    );
    result.coverage_reports = remesher.coverage_reports().to_vec();

    // The save below fails on empty verts: name the real cause (a
    // collapsed remesh), never the disk.
    if remeshed_vertices.is_empty() {
        let noun = if result.island_count == 1 {
            "island"
        } else {
            "islands"
        };
        result.error = format!(
            "remeshing produced an empty mesh (all {} {noun} dropped); nothing written to '{}'. Try a larger --target-quads",
            result.island_count,
            output_path.display()
        );
        return result;
    }

    let uvs = if config.emit_uvs {
        Some(remesher.remeshed_vertex_uvs())
    } else {
        None
    };
    if !save_mesh(output_path, remeshed_vertices, remeshed_quads, uvs) {
        result.error = format!("failed to write {}", output_path.display());
        return result;
    }

    result.elapsed_seconds = start_time.elapsed().as_secs_f64();
    result.ok = true;
    result
}

fn model_type_name(model_type: ModelType) -> &'static str {
    if model_type == ModelType::Organic {
        "organic"
    } else {
        "hardsurface"
    }
}

/// `--model-type` as reported: the explicit flag value or `auto`.
fn requested_model_type_name(model_type: Option<ModelType>) -> &'static str {
    model_type.map_or("auto", model_type_name)
}

fn write_multi_header(report: &mut Report, config: &Config) {
    report.line("retopo Report");
    report.line("==================");
    report.blank();
    report.line(&format!("Edge scaling: {}", g_format(config.edge_scaling)));
    report.line(&format!(
        "Sharp edge degrees: {}",
        g_format(config.sharp_edge_degrees)
    ));
    report.line(&format!(
        "Smooth normal degrees: {}",
        g_format(config.smooth_normal_degrees)
    ));
    report.line(&format!("Adaptivity: {}", g_format(config.adaptivity)));
    report.line(&format!("Anisotropy: {}", g_format(config.anisotropy)));
    report.line(&format!(
        "Model type: {}",
        requested_model_type_name(config.model_type)
    ));
    report.blank();
}

/// Collect the batch inputs: regular files with a supported extension,
/// following symlinks, sorted by name. Also collects skipped non-mesh
/// files, sorted (reported as one `note:` by the caller, never
/// silently; names only under `--verbose`).
fn collect_batch_inputs(config: &Config) -> Result<(Vec<String>, Vec<String>), CliError> {
    let entries = match std::fs::read_dir(&config.input) {
        Ok(entries) => entries,
        Err(err) => {
            return Err(CliError::usage(format!(
                "retopo: error: cannot read directory {}: {}.",
                config.input.display(),
                os_reason(&err)
            )));
        }
    };
    let mut inputs: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                return Err(CliError::usage(format!(
                    "retopo: error: cannot read directory {}: {}.",
                    config.input.display(),
                    os_reason(&err)
                )));
            }
        };
        // `metadata` follows symlinks: a symlink to a mesh counts.
        let path = entry.path();
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => {}
            _ => continue,
        }
        let name = path.to_string_lossy().to_string();
        if glb_io::is_supported_input_extension(&name) {
            inputs.push(name);
        } else {
            skipped.push(name);
        }
    }
    inputs.sort();
    skipped.sort();
    if inputs.is_empty() {
        return Err(CliError::usage(format!(
            "retopo: error: no .obj/.glb files in {}.",
            config.input.display()
        )));
    }
    Ok((inputs, skipped))
}

/// Load `--guides`/`--features`/`--density`, rejecting them in batch
/// mode (they address one specific mesh). All failures are usage
/// errors (exit 2): unreadable/malformed files fail before any mesh
/// loads.
fn load_constraints(config: &Config, batch: bool) -> Result<Constraints, CliError> {
    if batch && config.guides.is_some() {
        return Err(CliError::usage(
            "retopo: error: --guides needs a single input mesh, not a batch directory.",
        ));
    }
    if batch && config.features.is_some() {
        return Err(CliError::usage(
            "retopo: error: --features needs a single input mesh, not a batch directory.",
        ));
    }
    if batch && config.density.is_some() {
        return Err(CliError::usage(
            "retopo: error: --density needs a single input mesh, not a batch directory.",
        ));
    }
    if batch && config.skeleton.is_some() {
        return Err(CliError::usage(
            "retopo: error: --skeleton needs a single input mesh, not a batch directory.",
        ));
    }
    let mut constraints = Constraints::default();
    if let Some(path) = &config.guides {
        parse_guides_file(path, &mut constraints.guides, "--guides")?;
    }
    if let Some(path) = &config.features {
        parse_guides_file(path, &mut constraints.features, "--features")?;
    }
    if let Some(path) = &config.density {
        parse_density_file(path, &mut constraints.density)?;
    }
    if let Some(path) = &config.skeleton {
        parse_skeleton_file(path, &mut constraints.skeleton)?;
    }
    Ok(constraints)
}

/// Batch guard: a nonexistent `--output` whose final component has a
/// mesh extension is a mistyped file, not a directory to create.
fn output_looks_like_file(output: &std::path::Path) -> bool {
    glb_io::is_supported_input_extension(&file_name_of(output))
}

/// Fail-fast output check (single-file and `--lods` runs never create
/// directories): the parent must exist and be a directory. Bare file
/// names resolve against the working directory (proven at save time).
fn probe_output_parent(path: &std::path::Path) -> Result<(), String> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => return Ok(()),
    };
    match std::fs::metadata(parent) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err("not a directory".to_string()),
        Err(err) => Err(os_reason(&err)),
    }
}

/// Multi-mode load failure: one stderr line, the byte-stable stdout
/// `FAILED to load` line, and a `Failed:` report entry (failed inputs
/// are no longer silent in `--report`).
fn report_load_failure(
    report: Option<&mut Report>,
    input_path: &str,
    failure: &LoadFailure,
    file_label: &str,
    failed_files: &mut Vec<String>,
    fail_name: &str,
) {
    eprintln!(
        "retopo: error: cannot {} input '{input_path}': {}.",
        failure.verb(),
        failure.reason()
    );
    println!("{file_label}FAILED to load {input_path}");
    if let Some(report) = report {
        report.line(&format!("Input file: {input_path}"));
        report.line(&format!(
            "Failed: cannot {} input: {}",
            failure.verb(),
            failure.reason()
        ));
        report.blank();
    }
    push_failed(failed_files, fail_name);
}

fn push_failed(failed_files: &mut Vec<String>, name: &str) {
    if !failed_files.iter().any(|n| n == name) {
        failed_files.push(name.to_string());
    }
}

pub(crate) fn run_multi_mode(config: &Config, batch: bool) -> i32 {
    let constraints = match load_constraints(config, batch) {
        Ok(constraints) => constraints,
        Err(error) => {
            error.emit();
            return 2;
        }
    };
    if batch {
        let (inputs, skipped) = match collect_batch_inputs(config) {
            Ok(collected) => collected,
            Err(error) => {
                error.emit();
                return 2;
            }
        };
        if !skipped.is_empty() {
            let noun = if skipped.len() == 1 { "file" } else { "files" };
            eprintln!(
                "note: skipped {} non-mesh {noun} in {}",
                skipped.len(),
                config.input.display()
            );
            if config.verbose {
                for name in &skipped {
                    eprintln!("note: skipped: {}", file_name_of(Path::new(name)));
                }
            }
        }
        return run_multi_inputs(config, true, &inputs, &constraints);
    }
    run_multi_inputs(
        config,
        false,
        &[config.input.to_string_lossy().into_owned()],
        &constraints,
    )
}

/// The multi-mode input loop, shared by batch and `--lods` runs.
fn run_multi_inputs(
    config: &Config,
    batch: bool,
    inputs: &[String],
    constraints: &Constraints,
) -> i32 {
    if batch {
        match std::fs::metadata(&config.output) {
            Ok(meta) if !meta.is_dir() => {
                eprintln!(
                    "retopo: error: --output must be a directory when --input is a directory."
                );
                return 2;
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if output_looks_like_file(&config.output) {
                    eprintln!(
                        "retopo: error: --input is a directory, so --output must be a directory: '{}' looks like a file (hint: drop the extension or point --output at an existing directory).",
                        config.output.display()
                    );
                    return 2;
                }
            }
            Err(_) => {}
        }
        if let Err(err) = std::fs::create_dir_all(&config.output) {
            eprintln!(
                "retopo: error: cannot create output directory {}: {}.",
                config.output.display(),
                os_reason(&err)
            );
            return 1;
        }
    }

    let targets: Vec<i64> = if config.lod_targets.is_empty() {
        vec![config.target_quads as i64]
    } else {
        config.lod_targets.clone()
    };
    let lod_mode = !config.lod_targets.is_empty();

    let mut report: Option<Report> = None;
    if let Some(path) = &config.report {
        let mut opened = match Report::create(path) {
            Ok(opened) => opened,
            Err(err) => {
                eprintln!(
                    "retopo: error: cannot write --report file '{}': {}.",
                    path.display(),
                    os_reason(&err)
                );
                return 1;
            }
        };
        write_multi_header(&mut opened, config);
        report = Some(opened);
    }
    if !batch && lod_mode {
        // Fail fast: rung outputs land next to `--output`, whose parent
        // is never created for us.
        if let Err(reason) = probe_output_parent(&config.output) {
            eprintln!(
                "retopo: error: cannot write output '{}': {reason}.",
                config.output.display()
            );
            return 1;
        }
    }

    let mut failed_files: Vec<String> = Vec::new();

    for input_path in inputs {
        let file_label = if batch {
            let name = file_name_of(Path::new(input_path));
            if lod_mode {
                format!("FILE {name} ")
            } else {
                format!("FILE {name}: ")
            }
        } else {
            String::new()
        };
        let fail_name = if batch {
            file_name_of(Path::new(input_path))
        } else {
            input_path.clone()
        };

        let loaded = match load_mesh(Path::new(input_path)) {
            Ok(loaded) => loaded,
            Err(failure) => {
                report_load_failure(
                    report.as_mut(),
                    input_path,
                    &failure,
                    &file_label,
                    &mut failed_files,
                    &fail_name,
                );
                continue;
            }
        };
        report_loaded(&loaded, config.quiet);
        warn_dropped_non_finite(loaded.weld_stats.non_finite_dropped);

        for (rung, target) in targets.iter().enumerate() {
            let output_path = if batch {
                let in_file = Path::new(input_path);
                let raw_name = file_name_of(in_file);
                let (stem, lod_ext) = cpp_stem_ext(&raw_name);
                if lod_mode {
                    config.output.join(format!("{stem}_lod{rung}{lod_ext}"))
                } else {
                    config.output.join(raw_name)
                }
            } else {
                lod_output_path(&config.output, rung)
            };
            let mut label = file_label.clone();
            if lod_mode {
                label.push_str(&format!("LOD {rung}: "));
            }

            let result = remesh_loaded_mesh(
                config,
                &loaded.vertices,
                &loaded.triangles,
                constraints,
                *target,
                &output_path,
            );
            if !result.ok {
                eprintln!("retopo: error: {fail_name}: {}.", result.error);
                println!("{label}FAILED {}", result.error);
                if let Some(report) = report.as_mut() {
                    report.line(&format!("Input file: {input_path}"));
                    report.line(&format!("Output file: {}", output_path.display()));
                    report.line(&format!("Target quads: {target}"));
                    report.line(&format!("Failed: {}", result.error));
                    report.blank();
                }
                push_failed(&mut failed_files, &fail_name);
                continue;
            }
            if result.failed_islands > 0 {
                if batch {
                    let name = file_name_of(Path::new(input_path));
                    eprintln!(
                        "retopo: warning: FILE {name}: {} of {} islands produced no output and {} dropped from the mesh.",
                        result.failed_islands,
                        result.island_count,
                        island_verb(result.failed_islands)
                    );
                } else {
                    eprintln!(
                        "retopo: warning: {} of {} islands produced no output and {} dropped from the mesh.",
                        result.failed_islands,
                        result.island_count,
                        island_verb(result.failed_islands)
                    );
                }
            }
            if !result.coverage_reports.is_empty() {
                let name = batch.then(|| file_name_of(Path::new(input_path)));
                print_coverage_warnings(&result.coverage_reports, name.as_deref());
            }
            if !config.quiet {
                print_close_line(
                    result.quad_count,
                    result.non_quad_count,
                    result.vertex_count,
                    result.elapsed_seconds,
                );
            }
            print_rung_line(
                &label,
                &output_path,
                *target,
                result.quad_count,
                result.non_quad_count,
                result.vertex_count,
                result.elapsed_seconds,
            );
            if let Some(report) = report.as_mut() {
                report.line(&format!("Input file: {input_path}"));
                report.line(&format!("Output file: {}", output_path.display()));
                report.line(&format!("Target quads: {target}"));
                report.line("Results:");
                report.line(&format!("  Islands: {}", result.island_count));
                report.line(&format!("  Failed islands: {}", result.failed_islands));
                report.line(&format!("  Quads: {}", result.quad_count));
                report.line(&format!("  Non-quads: {}", result.non_quad_count));
                report.line(&format!("  Vertices: {}", result.vertex_count));
                report.line(&format!(
                    "  Total time: {} seconds",
                    g_format(result.elapsed_seconds)
                ));
                report.blank();
            }
        }
    }

    if let (Some(path), Some(report)) = (&config.report, report.take())
        && !report.finish()
    {
        eprintln!("retopo: error: failed to write {}.", path.display());
        return 1;
    }

    if batch {
        if failed_files.is_empty() {
            println!("Failed files: none");
        } else {
            print!("Failed files ({}):", failed_files.len());
            for name in &failed_files {
                print!(" {name}");
            }
            println!();
        }
    }
    if failed_files.is_empty() { 0 } else { 1 }
}

pub(crate) fn run_single_mode(config: &Config) -> i32 {
    let start_time = Instant::now();

    // Fail fast (multi-mode parity): constraint files before the mesh
    // loads, input before output/report writability, all before the
    // first remesh millisecond.
    let mut constraints = Constraints::default();
    if let Some(path) = &config.guides {
        if let Err(error) = parse_guides_file(path, &mut constraints.guides, "--guides") {
            error.emit();
            return 2;
        }
        if !config.quiet {
            eprintln!("Guide polylines: {}", constraints.guides.len());
        }
    }
    if let Some(path) = &config.features {
        if let Err(error) = parse_guides_file(path, &mut constraints.features, "--features") {
            error.emit();
            return 2;
        }
        if !config.quiet {
            eprintln!("Feature polylines: {}", constraints.features.len());
        }
    }
    if let Some(path) = &config.density
        && let Err(error) = parse_density_file(path, &mut constraints.density)
    {
        error.emit();
        return 2;
    }
    if let Some(path) = &config.skeleton {
        if let Err(error) = parse_skeleton_file(path, &mut constraints.skeleton) {
            error.emit();
            return 2;
        }
        if !config.quiet {
            eprintln!("Skeleton bones: {}", constraints.skeleton.len());
        }
    }

    let loaded: LoadedMesh = match load_mesh(&config.input) {
        Ok(loaded) => loaded,
        Err(failure) => {
            eprintln!(
                "retopo: error: cannot {} input '{}': {}.",
                failure.verb(),
                config.input.display(),
                failure.reason()
            );
            return 1;
        }
    };
    report_loaded(&loaded, config.quiet);
    warn_dropped_non_finite(loaded.weld_stats.non_finite_dropped);

    // The density count needs the mesh to judge (exit 1, still before
    // remeshing); unreadable/malformed masks already failed above.
    if !constraints.density.is_empty() {
        if let Err(message) = check_density_len(&constraints.density, loaded.vertices.len()) {
            eprintln!("retopo: error: {message}.");
            return 1;
        }
        if !config.quiet {
            eprintln!("Density multipliers: {}", constraints.density.len());
        }
    }

    let mut report: Option<Report> = None;
    if let Some(path) = &config.report {
        match Report::create(path) {
            Ok(opened) => report = Some(opened),
            Err(err) => {
                eprintln!(
                    "retopo: error: cannot write --report file '{}': {}.",
                    path.display(),
                    os_reason(&err)
                );
                return 1;
            }
        }
    }
    if let Err(reason) = probe_output_parent(&config.output) {
        eprintln!(
            "retopo: error: cannot write output '{}': {reason}.",
            config.output.display()
        );
        return 1;
    }

    let positive_quads = config.target_quads.max(0) as usize;
    let resolved = resolve_model(config, &loaded.vertices, &loaded.triangles);
    let density = density_with_skeleton(
        &constraints,
        &loaded.vertices,
        &loaded.triangles,
        positive_quads,
        config.verbose,
    );
    let mut remesher = AutoRemesher::new(&loaded.vertices, &loaded.triangles);
    configure_remesher(
        &mut remesher,
        config,
        &resolved,
        constraints.guides.clone(),
        constraints.features.clone(),
        &density,
        positive_quads.saturating_mul(2),
    );
    let progress_state = Mutex::new(ProgressState::default());
    if !config.quiet {
        attach_progress(&mut remesher, &progress_state);
    }

    if !remesher.remesh() {
        eprintln!("retopo: error: remeshing produced no result.");
        return 1;
    }
    let remesher = calibrated(remesher, config, positive_quads, |t| {
        let mut r = AutoRemesher::new(&loaded.vertices, &loaded.triangles);
        configure_remesher(
            &mut r,
            config,
            &resolved,
            constraints.guides.clone(),
            constraints.features.clone(),
            &density,
            t.saturating_mul(2),
        );
        r
    });

    if config.verbose {
        for line in remesher.phase_report() {
            eprintln!("  {line}");
        }
    }

    let remeshed_vertices = remesher.remeshed_vertices();
    let remeshed_quads = remesher.remeshed_quads();

    let mut input_islands: Vec<Vec<Vec<usize>>> = Vec::new();
    MeshSeparator::split_to_islands(&loaded.triangles, &mut input_islands);
    if config.verbose {
        let counts = remesher.island_output_quad_counts();
        for (i, island) in input_islands.iter().enumerate() {
            eprintln!(
                "  island {i}: {} input triangles, {} quads out",
                island.len(),
                counts.get(i).map_or("?".to_string(), |q| q.to_string())
            );
        }
    }
    let failed_islands = dropped_island_count(
        remesher.island_output_quad_counts(),
        &input_islands,
        &loaded.vertices,
        remeshed_vertices,
    );
    if failed_islands > 0 {
        eprintln!(
            "retopo: warning: {failed_islands} of {} islands produced no output and {} dropped from the mesh.",
            input_islands.len(),
            island_verb(failed_islands)
        );
    }
    print_coverage_warnings(remesher.coverage_reports(), None);

    let (quad_count, non_quad_count) = count_quad_faces(remeshed_quads);

    // The save below fails on empty verts: name the real cause (a
    // collapsed remesh), never the disk.
    if remeshed_vertices.is_empty() {
        let noun = if input_islands.len() == 1 {
            "island"
        } else {
            "islands"
        };
        eprintln!(
            "retopo: error: remeshing produced an empty mesh (all {} {noun} dropped); nothing written to '{}'. Try a larger --target-quads.",
            input_islands.len(),
            config.output.display()
        );
        return 1;
    }

    let uvs = if config.emit_uvs {
        Some(remesher.remeshed_vertex_uvs())
    } else {
        None
    };
    if !save_mesh(&config.output, remeshed_vertices, remeshed_quads, uvs) {
        eprintln!(
            "retopo: error: failed to write {}.",
            config.output.display()
        );
        return 1;
    }

    let elapsed_seconds = start_time.elapsed().as_secs_f64();
    if !config.quiet {
        print_close_line(
            quad_count,
            non_quad_count,
            remeshed_vertices.len(),
            elapsed_seconds,
        );
    }

    println!("=== retopo Report ===");
    println!("Input: {}", config.input.display());
    println!("Output: {}", config.output.display());
    println!("Islands: {}", input_islands.len());
    println!("Failed islands: {failed_islands}");
    println!("Quads: {quad_count}");
    println!("Non-quads: {non_quad_count}");
    println!("Vertices: {}", remeshed_vertices.len());
    println!("Time: {} seconds", g_format(elapsed_seconds));
    println!("==========================");

    if let (Some(path), Some(mut report)) = (&config.report, report.take()) {
        report.line("retopo Report");
        report.line("==================");
        report.blank();
        report.line(&format!("Input file: {}", config.input.display()));
        report.line(&format!("Output file: {}", config.output.display()));
        report.line(&format!("Target quads: {}", config.target_quads));
        report.line(&format!("Edge scaling: {}", g_format(config.edge_scaling)));
        report.line(&format!(
            "Sharp edge degrees: {}",
            g_format(config.sharp_edge_degrees)
        ));
        report.line(&format!(
            "Smooth normal degrees: {}",
            g_format(config.smooth_normal_degrees)
        ));
        report.line(&format!("Adaptivity: {}", g_format(config.adaptivity)));
        report.line(&format!("Anisotropy: {}", g_format(config.anisotropy)));
        report.line(&format!(
            "Model type: {}{}",
            model_type_name(resolved.model_type),
            if resolved.auto { " (auto)" } else { "" }
        ));
        report.blank();
        report.line("Results:");
        report.line(&format!("  Islands: {}", input_islands.len()));
        report.line(&format!("  Failed islands: {failed_islands}"));
        report.line(&format!("  Quads: {quad_count}"));
        report.line(&format!("  Non-quads: {non_quad_count}"));
        report.line(&format!("  Vertices: {}", remeshed_vertices.len()));
        report.line(&format!(
            "  Total time: {} seconds",
            g_format(elapsed_seconds)
        ));
        if !report.finish() {
            eprintln!("retopo: error: failed to write {}.", path.display());
            return 1;
        }
    }

    0
}

#[cfg(test)]
mod model_chooser_tests {
    use super::*;

    fn parse(args: &[&str]) -> Config {
        let mut argv: Vec<String> = vec![
            "retopo".to_string(),
            "-i".into(),
            "a.obj".into(),
            "-o".into(),
            "b.obj".into(),
        ];
        argv.extend(args.iter().map(|s| s.to_string()));
        match crate::args::parse_args(&argv) {
            Ok(crate::args::Action::Run(cfg)) => cfg,
            _ => panic!("expected Action::Run for {args:?}"),
        }
    }

    /// A flat panel plus a thin 90-degree bevel strip: planar facets with
    /// triangle areas spanning orders of magnitude (hard-surface prop).
    fn panel_and_bevel() -> (Vec<Vector3>, Vec<Vec<usize>>) {
        let mut v = Vec::new();
        let mut t = Vec::new();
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
        let base = v.len();
        let n = 20usize;
        for i in 0..=n {
            v.push(Vector3::new(i as f64 * 0.5, 10.0, 0.0));
            v.push(Vector3::new(i as f64 * 0.5, 10.0, 0.1));
        }
        for i in 0..n {
            let a = base + 2 * i;
            t.push(vec![a, a + 2, a + 3]);
            t.push(vec![a, a + 3, a + 1]);
        }
        (v, t)
    }

    fn curved_grid(n: usize) -> (Vec<Vector3>, Vec<Vec<usize>>) {
        let mut v = Vec::new();
        for j in 0..=n {
            for i in 0..=n {
                let (i, j) = (i as f64, j as f64);
                v.push(Vector3::new(i, j, 0.1 * i.sin() * j.cos()));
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

    #[test]
    fn auto_picks_hardsurface_on_planar_facets_and_organic_on_curved() {
        // Default `--model-type` is auto (None): the chooser decides.
        let cfg = parse(&[]);
        assert_eq!(cfg.model_type, None);

        let (fv, ft) = panel_and_bevel();
        let flat = resolve_model(&cfg, &fv, &ft);
        assert_eq!(flat.model_type, ModelType::HardSurface, "{flat:?}");
        assert!(flat.auto);
        assert_eq!(flat.working_refinement, 3.0);

        let (cv, ct) = curved_grid(8);
        let curved = resolve_model(&cfg, &cv, &ct);
        assert_eq!(curved.model_type, ModelType::Organic, "{curved:?}");
        assert!(curved.auto);
        assert_eq!(curved.working_refinement, 2.0);
    }

    #[test]
    fn explicit_model_type_and_working_refinement_win_over_the_chooser() {
        let (fv, ft) = panel_and_bevel();

        // Explicit organic on a planar-faceted mesh: 2.0, no auto.
        let organic = parse(&["--model-type", "organic"]);
        let r = resolve_model(&organic, &fv, &ft);
        assert_eq!(r.model_type, ModelType::Organic);
        assert!(!r.auto);
        assert_eq!(r.working_refinement, 2.0);

        // Explicit hardsurface: 3.0 even on a curved mesh.
        let (cv, ct) = curved_grid(8);
        let hard = parse(&["--model-type", "hardsurface"]);
        let r = resolve_model(&hard, &cv, &ct);
        assert_eq!(r.model_type, ModelType::HardSurface);
        assert!(!r.auto);
        assert_eq!(r.working_refinement, 3.0);

        // Explicit working refinement always wins over the auto verdict.
        let pinned = parse(&["--working-refinement", "2.0"]);
        let r = resolve_model(&pinned, &fv, &ft);
        assert_eq!(r.model_type, ModelType::HardSurface);
        assert!(r.auto);
        assert_eq!(r.working_refinement, 2.0);

        // Auto is also accepted by name.
        let auto = parse(&["--model-type", "auto"]);
        assert_eq!(auto.model_type, None);
        let r = resolve_model(&auto, &fv, &ft);
        assert_eq!(r.model_type, ModelType::HardSurface);
        assert!(r.auto);
    }
}

#[cfg(test)]
mod island_accounting_tests {
    use super::*;

    fn tri(a: usize, b: usize, c: usize) -> Vec<usize> {
        vec![a, b, c]
    }

    #[test]
    fn engine_counts_zero_means_failed() {
        // Every 0-output island counts as failed, whatever stage ate it
        // (empty resample, cover failure, or starved extraction).
        let islands = vec![vec![tri(0, 1, 2)], vec![tri(3, 4, 5)], vec![tri(6, 7, 8)]];
        let verts = vec![Vector3::new(0.0, 0.0, 0.0); 9];
        assert_eq!(
            dropped_island_count(&[880, 112, 0], &islands, &verts, &verts),
            1
        );
        assert_eq!(
            dropped_island_count(&[5, 7, 9], &islands, &verts, &verts),
            0
        );
        assert_eq!(
            dropped_island_count(&[0, 0, 0], &islands, &verts, &verts),
            3
        );
    }

    #[test]
    fn bbox_fallback_catches_dropped_islands() {
        // Length mismatch (defensive only: engine counts align 1:1 with
        // input islands) falls back to the bbox heuristic.
        let islands = vec![vec![tri(0, 1, 2)], vec![tri(3, 4, 5)]];
        let input = vec![
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(1.0, 0.0, 0.0),
            Vector3::new(0.0, 1.0, 0.0),
            Vector3::new(50.0, 50.0, 50.0),
            Vector3::new(51.0, 50.0, 50.0),
            Vector3::new(50.0, 51.0, 50.0),
        ];
        let near_first = vec![Vector3::new(0.5, 0.5, 0.0)];
        assert_eq!(
            dropped_island_count(&[1], &islands, &input, &near_first),
            1,
            "far island with no nearby output counts as dropped"
        );
        let near_both = vec![Vector3::new(0.5, 0.5, 0.0), Vector3::new(50.5, 50.5, 50.0)];
        assert_eq!(dropped_island_count(&[1], &islands, &input, &near_both), 0);
    }
}

#[cfg(test)]
mod batch_guard_tests {
    use super::*;

    #[test]
    fn file_looking_outputs_spotted() {
        assert!(output_looks_like_file(Path::new("somefile.obj")));
        assert!(output_looks_like_file(Path::new("UP.GLB")));
        assert!(output_looks_like_file(Path::new("a/b/c.glb")));
        assert!(!output_looks_like_file(Path::new("remeshed")));
        assert!(!output_looks_like_file(Path::new("out.d")));
        assert!(!output_looks_like_file(Path::new("dir.objects/x")));
    }

    #[test]
    fn output_probe_catches_missing_parents() {
        assert!(probe_output_parent(Path::new("bare.obj")).is_ok());
        assert!(probe_output_parent(Path::new("/tmp")).is_ok());
        let missing = probe_output_parent(Path::new("/tmp/ux-probe-does-not-exist-ux/x.obj"));
        assert_eq!(missing, Err("no such file or directory".to_string()));
    }
}

#[cfg(test)]
mod exact_count_budget_tests {
    use super::*;
    use std::cell::Cell;

    fn tetrahedron() -> (Vec<Vector3>, Vec<Vec<usize>>) {
        let verts = vec![
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(1.0, 0.0, 0.0),
            Vector3::new(0.5, 0.866_025_4, 0.0),
            Vector3::new(0.5, 0.288_675_1, 0.816_496_6),
        ];
        let tris = vec![vec![0, 2, 1], vec![0, 1, 3], vec![1, 2, 3], vec![2, 0, 3]];
        (verts, tris)
    }

    #[test]
    fn exact_count_second_budget_enforces_three_quarter_cutoff() {
        let total = Duration::from_secs(180);
        assert_eq!(
            exact_count_second_budget(Duration::from_secs(100), total),
            Some(Duration::from_secs(80))
        );
        assert_eq!(
            exact_count_second_budget(Duration::from_secs(135), total),
            None
        );
        assert_eq!(
            exact_count_second_budget(Duration::from_secs(150), total),
            None
        );
    }

    #[test]
    fn calibrated_with_budget_skips_retarget_when_budget_spent() {
        let (verts, tris) = tetrahedron();
        let make = |target_tris: usize| {
            let mut r = AutoRemesher::new(&verts, &tris);
            r.set_v2_engine(true);
            r.set_target_triangle_count(target_tris);
            r.set_symmetry_enabled(false);
            r.set_quiet(true);
            r
        };
        let mut first = make(200);
        assert!(first.remesh());
        let expected_quads = first.remeshed_quads().len();
        assert!(expected_quads > 0 && expected_quads < 900);

        let Ok(crate::args::Action::Run(cfg)) = crate::args::parse_args(&[
            "retopo".to_string(),
            "-i".to_string(),
            "in.obj".to_string(),
            "-o".to_string(),
            "out.obj".to_string(),
        ]) else {
            panic!("default args parse");
        };

        let mut first_under = make(200);
        assert!(first_under.remesh());
        let under_calls = Cell::new(0usize);
        let seen_budget = Cell::new(None);
        let _ = calibrated_with_budget(
            first_under,
            Duration::from_secs(120),
            Some(Duration::from_secs(180)),
            &cfg,
            1000,
            |t| {
                under_calls.set(under_calls.get() + 1);
                let r = make(t.saturating_mul(2));
                seen_budget.set(r.retry_budget());
                r
            },
        );
        assert_eq!(under_calls.get(), 1, "under-budget pass 1 runs retarget");
        assert_eq!(seen_budget.get(), Some(AutoRemesher::DEFAULT_RETRY_BUDGET));

        let calls = Cell::new(0usize);
        let kept = calibrated_with_budget(
            first,
            Duration::from_secs(140),
            Some(Duration::from_secs(180)),
            &cfg,
            1000,
            |t| {
                calls.set(calls.get() + 1);
                make(t.saturating_mul(2))
            },
        );
        assert_eq!(
            calls.get(),
            0,
            "over-budget pass 1 must skip exact-count rerun"
        );
        assert_eq!(kept.remeshed_quads().len(), expected_quads);
    }
}
