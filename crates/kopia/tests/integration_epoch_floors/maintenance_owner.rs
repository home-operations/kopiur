//! `maintenance set --owner` does not rewrite the schedule runs history.

use super::*;

/// Read `kopia maintenance info --json` as RAW BYTES.
///
/// The typed [`kopiur_kopia::MaintenanceInfo`] deliberately drops the per-task `runs`
/// history ("its shape is large and unstable"), so a byte-exact claim about `runs` cannot
/// be made through it — this shells out for the unparsed output on purpose.
fn raw_maintenance_info(config_dir: &std::path::Path) -> String {
    let out = std::process::Command::new("kopia")
        .args(["maintenance", "info", "--json"])
        .env("KOPIA_PASSWORD", PASSWORD)
        .env("KOPIA_CONFIG_PATH", config_path(config_dir))
        .env("KOPIA_CACHE_DIRECTORY", config_dir.join("cache"))
        .env("KOPIA_LOG_DIR", config_dir.join("logs"))
        .env("KOPIA_CHECK_FOR_UPDATES", "false")
        .output()
        .expect("run kopia maintenance info --json");
    assert!(
        out.status.success(),
        "maintenance info failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("maintenance info emits UTF-8 JSON")
}

/// The `"runs": …` tail of kopia's own emitted JSON, verbatim.
///
/// `runs` is the last key kopia writes, so everything from the marker onward IS the run
/// history — comparing these slices is a true byte comparison of kopia's output, not of a
/// re-serialized parse. The marker is asserted rather than defaulted: if a future kopia
/// reorders the object, this test must fail loudly instead of silently comparing "".
fn runs_tail(raw: &str) -> &str {
    let at = raw
        .find("\"runs\":")
        .expect("maintenance info --json must carry a `runs` key");
    &raw[at..]
}

#[tokio::test]
#[cfg_attr(not(feature = "integration"), ignore)]
async fn maintenance_set_owner_does_not_rewrite_schedule_runs() {
    let (client, _repo, cfg) = fresh_repo().await;

    // A run history to protect. Without this the whole test is vacuous: a fresh repository
    // reports `"runs": null`, which is trivially identical to itself.
    client
        .maintenance_run(MaintenanceMode::Full)
        .await
        .expect("full maintenance");
    let before = raw_maintenance_info(cfg.path());
    assert!(
        runs_tail(&before).contains("\"success\":true"),
        "the fixture must actually have recorded runs, or this proves nothing: {}",
        runs_tail(&before)
    );

    // (1) `--owner me`, the call kopiur's restamp path makes. It resolves to the current
    // `user@host`, so on a freshly created repository it is also a no-op write — which is
    // why (2) exists.
    client
        .maintenance_set_owner_me()
        .await
        .expect("maintenance set --owner me");
    let after_me = raw_maintenance_info(cfg.path());
    assert_eq!(
        runs_tail(&before),
        runs_tail(&after_me),
        "`maintenance set --owner me` must leave schedule.runs byte-identical"
    );

    // (2) A GENUINE owner change, so the claim is not resting on kopia short-circuiting an
    // unchanged write. This is the version the before/after run-delta work depends on: a
    // restamp that handed the lease to this pod must not disturb the history the delta is
    // measured over.
    client
        .maintenance_set_owner("kopiur-probe@elsewhere")
        .await
        .expect("maintenance set --owner <other>");
    let after_other = raw_maintenance_info(cfg.path());
    assert!(
        after_other.contains("kopiur-probe@elsewhere"),
        "the owner change must have actually taken: {after_other}"
    );
    assert_eq!(
        runs_tail(&before),
        runs_tail(&after_other),
        "a REAL owner change must also leave schedule.runs byte-identical"
    );
}
