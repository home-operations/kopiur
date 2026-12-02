// --- #689 ratchet: every mover dispatcher honors repository suspend ------

/// The production half of a source file: inline `mod tests { … }` blocks
/// are cut off so a test calling the gate cannot satisfy the ratchet.
fn production(src: &str) -> &str {
    src.split("#[cfg(test)]\nmod tests {").next().unwrap_or(src)
}

/// Modules that launch mover work against a repository and MUST consult the
/// shared availability gate (so a suspended `Repository` OR
/// `ClusterRepository` holds them). Paths are relative to `src/`. An entry
/// ending in `/` names a whole module directory (its production files): a
/// reconciler split across files builds its Job in one and consults the gate
/// in another, so the module — not one file — is what is gated.
const GATED_DISPATCHERS: &[&str] = &[
    // Snapshot pin/unpin (the pin mover Job is built and gated in this file).
    "snapshot/pin.rs",
    // Restores (first launch): the Job is built in `restore/mover/spec.rs`, the
    // gate is consulted in `restore/readiness_gate.rs`.
    "restore/",
    // Retention prunes + verification (`verification::verify_step` is only
    // ever driven over this module's ready subset, which `readiness` computes).
    "snapshot_policy/readiness.rs",
    // Seeding a repository FROM another repository. `arm_seed` (the seed's
    // dispatch decision) and its gate call are in the same file; the seeding
    // Job itself is the bootstrap Job (`repository/bootstrap/launch_job.rs`),
    // so there is no separate builder to pair here in `GATED_VIA`.
    "repo_seed/arm.rs",
];

/// Job builders of a reconciler split across files whose availability gate is
/// consulted in a SIBLING step of the same pass: `(builder, gate file)`. The
/// gate file must consult the gate, and the builder must stay reachable only
/// past it (pinned for the backup launch by `snapshot::launch::launch_run`
/// calling `pre_launch_holds` before `launch_admitted`, see
/// `the_backup_launch_consults_the_gate_before_building_its_job`).
const GATED_VIA: &[(&str, &str)] = &[
    // Backups (first launch): `launch_run` runs `pre_launch_holds`, whose
    // repository hold consults the gate, before `create_mover_job` builds the Job.
    ("snapshot/launch_job.rs", "snapshot/launch_gates.rs"),
    // Maintenance, owned and externally authored alike: `reconcile_inner` takes
    // `held_behind_repository` (which consults the maintainable gate) before it
    // reaches `spawn_maintenance_job`.
    ("maintenance/job.rs", "maintenance/hold.rs"),
    // `snapshot migrate` runs (source AND destination repositories):
    // `reconcile_inner` runs `endpoint_hold` (which consults the gate for both
    // endpoints) before `drive_schedule`, whose driver spawns the Job.
    (
        "snapshot_replication/job.rs",
        "snapshot_replication/reconcile.rs",
    ),
    // `sync-to` runs (source repository): `reconcile_inner` consults the gate
    // before `drive_schedule`, whose driver spawns the Job.
    (
        "repository_replication/job.rs",
        "repository_replication/reconcile.rs",
    ),
];

/// Modules that build mover Jobs but are deliberately NOT behind the
/// availability gate, each with the reason. Adding a file here is a design
/// decision that must be defended in review.
const EXEMPT_JOB_BUILDERS: &[(&str, &str)] = &[
    (
        "repository/bootstrap/launch_job.rs",
        "the Repository / ClusterRepository bootstrap itself: each kind's own `spec.suspend` \
         branch (repository.rs, cluster_repository/reconcile.rs) returns before bootstrap",
    ),
    (
        "verification/spawn.rs",
        "verify Jobs are spawned only from snapshot_policy's ready (non-suspended) subset",
    ),
    (
        "snapshot/snapdel_fire.rs",
        "batched snapshot deletes (`snapdel-*`) are finalizer work: they run while a \
         Snapshot CR — or the namespace containing it — is being deleted, and holding them \
         behind repository suspend would strand those finalizers. They are bounded by the \
         per-repository mass-deletion breaker and the batch throttle instead. (Before the \
         snapshot reconciler was split this builder sat in `snapshot/mod.rs` and was \
         credited to the backup launch's gate without ever consulting it; this records \
         that existing, ungated behaviour explicitly.)",
    ),
];

/// A test module (`tests.rs`, or a file in the `tests/` / `*_tests/`
/// directories a split test module lives in) — never a dispatcher.
fn is_test_source(rel: &str) -> bool {
    rel.ends_with("tests.rs") || rel.contains("tests/")
}

/// Whether `rel` is covered by a `GATED_DISPATCHERS` entry (the file itself,
/// or a module directory containing it).
fn is_gated(rel: &str) -> bool {
    GATED_DISPATCHERS
        .iter()
        .any(|g| *g == rel || (g.ends_with('/') && rel.starts_with(g)))
        || GATED_VIA.iter().any(|(builder, _)| *builder == rel)
}

/// The production source of a `GATED_DISPATCHERS` entry: the file, or every
/// production file of a module directory, concatenated.
fn gated_production_source(entry: &str) -> String {
    let base = src_dir();
    let rels = if entry.ends_with('/') {
        let mut files = Vec::new();
        rel_rust_files(&base.join(entry), &base, &mut files);
        files.sort();
        files.retain(|f| !is_test_source(f));
        files
    } else {
        vec![entry.to_string()]
    };
    rels.iter()
        .map(|rel| {
            let src = std::fs::read_to_string(base.join(rel)).expect("read dispatcher");
            production(&src).to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn src_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rel_rust_files(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("read src dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            rel_rust_files(&path, base, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let rel = path.strip_prefix(base).expect("under src");
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

#[test]
fn every_gated_dispatcher_consults_the_repository_availability_gate() {
    let entries = GATED_DISPATCHERS
        .iter()
        .copied()
        .chain(GATED_VIA.iter().map(|(_, gate)| *gate));
    for rel in entries {
        let prod = gated_production_source(rel);
        assert!(
            prod.contains("repository_availability_cached(")
                || prod.contains("repository_maintainable_cached("),
            "{rel}: launches mover work but never consults the shared repository \
                 availability gate, so a suspended Repository/ClusterRepository would not \
                 hold it (#689). Match on io::repository_availability_cached (or \
                 repository_maintainable_cached for maintenance)."
        );
    }
    // The repositories' own suspend branches stay in place.
    for rel in ["repository.rs", "cluster_repository/reconcile.rs"] {
        let src = std::fs::read_to_string(src_dir().join(rel)).expect("read repo reconciler");
        assert!(
            production(&src).contains("if repo.spec.suspend {"),
            "{rel}: lost its own spec.suspend branch"
        );
    }
}

/// The ratchet half: a NEW module that builds a mover Job fails this test
/// until it is classified as gated (and actually gated) or exempt (with a
/// reason), so the #689 class of bug — a dispatcher that ignores repository
/// suspend — cannot be reintroduced silently.
#[test]
fn every_mover_job_builder_is_classified_gated_or_exempt() {
    let base = src_dir();
    let mut files = Vec::new();
    rel_rust_files(&base, &base, &mut files);
    files.sort();
    let mut unclassified = Vec::new();
    for rel in &files {
        // Test modules (`tests.rs`, and the `tests/` / `*_tests/` directories
        // a split test module lives in) are not dispatchers.
        if is_test_source(rel) || rel == "jobs.rs" {
            continue;
        }
        let src = std::fs::read_to_string(base.join(rel)).expect("read source");
        if !production(&src).contains("jobs::build_job(") {
            continue;
        }
        let gated = is_gated(rel);
        let exempt = EXEMPT_JOB_BUILDERS.iter().any(|(f, _)| f == rel);
        if !gated && !exempt {
            unclassified.push(rel.clone());
        }
    }
    assert!(
        unclassified.is_empty(),
        "these modules build mover Jobs but are neither in GATED_DISPATCHERS nor \
             EXEMPT_JOB_BUILDERS: {unclassified:?}. Gate them on \
             io::repository_availability_cached (a suspended repository must hold them, \
             #689) and list them, or exempt them with a reason."
    );
    // And the lists themselves stay honest: every entry names a real file.
    for rel in GATED_DISPATCHERS
        .iter()
        .copied()
        .chain(GATED_VIA.iter().flat_map(|(b, g)| [*b, *g]))
        .chain(EXEMPT_JOB_BUILDERS.iter().map(|(f, _)| *f))
    {
        assert!(
            files
                .iter()
                .any(|f| f == rel || (rel.ends_with('/') && f.starts_with(rel))),
            "stale ratchet entry: {rel}"
        );
    }
}

/// The call-order half of [`GATED_VIA`] for the backup launch: the Job is built
/// in `launch_job.rs` but the availability gate is consulted in
/// `launch_gates.rs`, so pin that `launch_run` runs the pre-launch holds before
/// it hands the run to `launch_admitted` (which ends in `create_mover_job`), and
/// that the holds include the repository-availability hold.
#[test]
fn the_backup_launch_consults_the_gate_before_building_its_job() {
    let launch = include_str!("../../../snapshot/launch.rs");
    let order = [
        "pre_launch_holds(pass",
        "launch_admitted(pass",
        "create_mover_job(pass",
    ];
    let mut last = 0;
    for call in order {
        let at = launch
            .find(call)
            .unwrap_or_else(|| panic!("snapshot/launch.rs: `{call}` is GONE"));
        assert!(
            at >= last,
            "snapshot/launch.rs: `{call}` runs before an earlier step of {order:?}; the \
             backup Job must only be built past the repository availability gate (#689)"
        );
        last = at;
    }
    let gates = include_str!("../../../snapshot/launch_gates.rs");
    let holds = gates
        .find("async fn pre_launch_holds(")
        .expect("snapshot/launch_gates.rs: pre_launch_holds");
    let body = &gates[holds..holds + gates[holds..].find("\n}\n").expect("fn end")];
    assert!(
        body.contains("hold_unavailable_repository(pass"),
        "pre_launch_holds no longer runs the repository availability hold (#689)"
    );
}

/// The call-order half of [`GATED_VIA`] for the split reconcilers other than the
/// backup launch: in each `(file, calls)` row the calls must appear in that
/// order, so the repository gate (consulted via the first call, in the pair's
/// gate file) runs before any call that reaches the pair's Job builder.
const GATE_BEFORE_BUILD: &[(&str, &str, &[&str])] = &[
    (
        "maintenance/reconcile.rs",
        include_str!("../../../maintenance/reconcile.rs"),
        &[
            "held_behind_repository(ctx",
            "handle_manual_run(",
            "spawn_maintenance_job(ctx",
        ],
    ),
    (
        "snapshot_replication/reconcile.rs",
        include_str!("../../../snapshot_replication/reconcile.rs"),
        &["endpoint_hold(ctx", "drive_schedule(&pass"],
    ),
    (
        "repository_replication/reconcile.rs",
        include_str!("../../../repository_replication/reconcile.rs"),
        &[
            "io::repository_availability_cached(ctx",
            "drive_schedule(&pass",
        ],
    ),
];

#[test]
fn split_reconcilers_consult_the_gate_before_building_their_job() {
    for (file, src, order) in GATE_BEFORE_BUILD {
        let prod = production(src);
        let mut last = 0;
        for call in *order {
            let at = prod
                .find(call)
                .unwrap_or_else(|| panic!("{file}: `{call}` is GONE"));
            assert!(
                at >= last,
                "{file}: `{call}` runs before an earlier step of {order:?}; the mover \
                 Job must only be built past the repository availability gate (#689)"
            );
            last = at;
        }
    }
}
