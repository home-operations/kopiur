use super::*;

/// [`REPO_SUBPATHS`] and the `node-seed` mise task must list exactly the
/// same directories.
///
/// This pairing has bitten this repo repeatedly, and it fails in the worst
/// possible way: a scenario adds a subpath to the Rust list only, the PVC
/// binds to a hostPath directory that was never created, and the mover's
/// failure looks like a kopia/permissions problem several minutes into a
/// CI-only run. The reverse (a stale entry in the shell loop) is harmless
/// but rots. Neither is caught by anything else, so it is caught here — in
/// the hermetic suite, seconds after the edit.
#[test]
fn every_repo_subpath_is_seeded_by_the_node_seed_task() {
    // CARGO_MANIFEST_DIR = crates/e2e; mise.toml is the crate's own.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("mise.toml");
    let toml = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("crates/e2e/mise.toml must be readable: {e}"));
    // The one `for s in <subpaths>; do` loop in the node-seed task. Matched
    // on the loop variable rather than the task name so a reformat of the
    // surrounding script cannot make this test silently vacuous.
    let seeded: Vec<&str> = toml
        .lines()
        .find_map(|l| {
            let rest = l.trim().strip_prefix("for s in ")?;
            rest.split_once("; do").map(|(list, _)| list)
        })
        .unwrap_or_else(|| {
            panic!("crates/e2e/mise.toml no longer has a `for s in ...; do` node-seed loop")
        })
        .split_whitespace()
        .collect();

    let in_rust: std::collections::BTreeSet<&str> = REPO_SUBPATHS.iter().copied().collect();
    let in_mise: std::collections::BTreeSet<&str> = seeded.iter().copied().collect();
    let missing: Vec<&&str> = in_rust.difference(&in_mise).collect();
    let extra: Vec<&&str> = in_mise.difference(&in_rust).collect();
    assert!(
        missing.is_empty(),
        "REPO_SUBPATHS lists {missing:?}, which the node-seed task never creates — the PVC \
             would bind to a hostPath directory that does not exist. Add them to the `for s in \
             ...` loop in crates/e2e/mise.toml"
    );
    assert!(
        extra.is_empty(),
        "the node-seed task creates {extra:?}, which no scenario claims — drop them from \
             crates/e2e/mise.toml or add them to REPO_SUBPATHS"
    );
    // Duplicates in either list are a copy/paste slip, not a lockstep
    // failure, and would make the set comparison above pass regardless.
    assert_eq!(
        in_rust.len(),
        REPO_SUBPATHS.len(),
        "duplicate in REPO_SUBPATHS"
    );
    assert_eq!(
        in_mise.len(),
        seeded.len(),
        "duplicate in the node-seed loop"
    );
}

fn e2e_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    let path = e2e_dir().join(rel);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} must be readable: {e}", path.display()))
}

/// The slow-mover fixture image must actually be BUILT and LOADED into kind
/// under exactly [`SLOW_MOVER_IMAGE`].
///
/// Same failure mode as the subpath lockstep above, one layer up: a scenario
/// points `KOPIUR_MOVER_IMAGE` at a tag the harness never built, every mover
/// Job wedges in `ErrImageNeverPull`, and the only symptom is a timeout
/// minutes into a CI-only run. Caught here in the hermetic suite instead.
#[test]
fn slow_mover_image_is_built_and_loaded_by_the_mise_tasks() {
    let toml = read("mise.toml");
    assert!(
        toml.contains(&format!("-t {SLOW_MOVER_IMAGE}")),
        "crates/e2e/mise.toml no longer tags the slow-mover fixture `{SLOW_MOVER_IMAGE}` \
             (expected a `docker build ... -t {SLOW_MOVER_IMAGE}` in the `image-mover-slow` task)"
    );
    let load = toml
        .lines()
        .find(|l| l.trim_start().starts_with("kind load docker-image"))
        .unwrap_or_else(|| {
            panic!("crates/e2e/mise.toml no longer has a `kind load docker-image` line")
        });
    for image in [MOVER_IMAGE, SLOW_MOVER_IMAGE] {
        assert!(
            load.split_whitespace().any(|w| w == image),
            "`{image}` is not in the `kind load docker-image` line of crates/e2e/mise.toml, \
                 so a pod referencing it can never start (pullPolicy is Never): {load}"
        );
    }
    // The build step is only reachable once the real mover image exists, and
    // `images-load` is the single step both the local and CI paths run.
    assert!(
        toml.contains("mise run //crates/e2e:image-mover-slow"),
        "nothing invokes the `image-mover-slow` task — CI shards skip `images` \
             (KOPIUR_E2E_SKIP_BUILD=1), so the build must hang off `images-load`"
    );
}

/// [`CHART_MOVER_IMAGE`] must be exactly what `deploy/e2e/values.yaml`
/// renders, or restoring the fixture leaves the controller Deployment
/// subtly different from its helm-installed state.
#[test]
fn chart_mover_image_matches_the_e2e_values_file() {
    let values = read("../../deploy/e2e/values.yaml");
    // The `mover:` block's image repository + tag (the only
    // `repository: docker.io/kopiur/mover` line in the file). The TAG is read
    // from the file too rather than hardcoded: a values-file retag would
    // otherwise leave this assertion passing against a tag the chart no longer
    // renders, which is the exact drift it exists to catch.
    let mut lines = values.lines().map(str::trim);
    let repo = lines
        .by_ref()
        .filter_map(|l| l.strip_prefix("repository: "))
        .find(|r| r.ends_with("/mover"))
        .unwrap_or_else(|| panic!("deploy/e2e/values.yaml has no mover image `repository:` line"));
    // The `tag:` immediately following that repository line, inside the same
    // `mover.image` block.
    let tag = lines
        .find_map(|l| l.strip_prefix("tag: "))
        .unwrap_or_else(|| panic!("deploy/e2e/values.yaml's mover image block has no `tag:` line"));
    assert_eq!(
        CHART_MOVER_IMAGE,
        format!("{repo}:{tag}"),
        "CHART_MOVER_IMAGE drifted from deploy/e2e/values.yaml's mover.image — restoring the \
             slow-mover fixture would write an env value the chart never rendered"
    );
    // Same image, two spellings: keep the tag identical so they cannot
    // silently diverge to different builds.
    assert!(
        CHART_MOVER_IMAGE.ends_with(MOVER_IMAGE),
        "CHART_MOVER_IMAGE ({CHART_MOVER_IMAGE}) must be the registry-qualified form of \
             MOVER_IMAGE ({MOVER_IMAGE})"
    );
}

/// The fixture image's build inputs must exist and stay wired to each other.
#[test]
fn slow_mover_dockerfile_wires_the_entrypoint_script() {
    let dockerfile = read("../../docker/Dockerfile.mover-slow");
    let script_path = "docker/slow-mover-entrypoint.sh";
    assert!(
        dockerfile.contains(script_path),
        "docker/Dockerfile.mover-slow no longer COPYs {script_path}"
    );
    assert!(
        dockerfile.contains(crate::slow_mover::DELAY_ENV),
        "docker/Dockerfile.mover-slow no longer bakes a default \
             {} — the fixture would fall back to the script's own default only",
        crate::slow_mover::DELAY_ENV
    );

    let script = read("../../docker/slow-mover-entrypoint.sh");
    for env in [
        crate::slow_mover::DELAY_ENV,
        crate::slow_mover::DELAY_OPS_ENV,
    ] {
        assert!(
            script.contains(env),
            "{script_path} never reads {env}, so the harness helper's knob is inert"
        );
    }
    // The script must exec the real mover, not re-run itself.
    assert!(
        script.contains("exec \"$MOVER\" \"$@\"")
            && script.contains("MOVER=/usr/local/bin/kopiur-mover"),
        "{script_path} must end by exec'ing /usr/local/bin/kopiur-mover with the original argv"
    );
}

/// A scenario that binds an isolated repo over a subpath nobody seeded must
/// be refused BEFORE its PV exists. The PV is `hostPath.type: Directory`, so
/// the alternative is a discovery pod stuck in `ContainerCreating` and a
/// `BootstrapDeadlineExceeded` eight minutes later that reads like a kopia
/// problem — which is exactly how `conc-verify-cap` (#892) failed.
#[test]
#[should_panic(expected = "is not in REPO_SUBPATHS")]
fn an_unseeded_repo_subpath_is_refused_with_the_fix() {
    assert_repo_subpath_is_seeded("never-seeded-by-anyone");
}

#[test]
fn every_declared_repo_subpath_passes_the_seeded_guard() {
    for subpath in REPO_SUBPATHS {
        assert_repo_subpath_is_seeded(subpath);
    }
}

/// The verify-cap scenario (#892, `tests/concurrency/verify_cap.rs`) owns
/// its repository; its directory must be declared so the node-seed lockstep
/// test above forces the mise loop to create it.
#[test]
fn the_verify_cap_scenario_repo_is_declared() {
    assert!(REPO_SUBPATHS.contains(&"conc-verify-cap"));
}
