use super::*;

// --- the mover imagePullPolicy decision (KOPIUR_MOVER_PULL_POLICY): the
// chart set this env var long before the controller read it; these pin the
// now-wired semantics — explicit wins, presence-inference is the fallback,
// unset+default-image leaves the cluster default in charge. ---

#[test]
#[serial]
fn pull_policy_explicit_wins_over_inference() {
    assert_eq!(
        effective_mover_pull_policy(Some(PullPolicy::Always), true),
        Some("Always")
    );
    assert_eq!(
        effective_mover_pull_policy(Some(PullPolicy::Never), true),
        Some("Never")
    );
    assert_eq!(
        effective_mover_pull_policy(Some(PullPolicy::IfNotPresent), false),
        Some("IfNotPresent")
    );
}

#[test]
#[serial]
fn pull_policy_unset_infers_from_image_override() {
    // A pinned (e.g. locally-loaded kind e2e) image must not be re-pulled.
    assert_eq!(
        effective_mover_pull_policy(None, true),
        Some("IfNotPresent")
    );
    // Default image, no explicit policy → the cluster default decides.
    assert_eq!(effective_mover_pull_policy(None, false), None);
}

#[test]
#[serial]
fn pull_policy_flag_parses_and_empty_means_unset() {
    let cfg = resolve(&["--mover-pull-policy", "Always"]);
    assert_eq!(cfg.mover_pull_policy, Some(PullPolicy::Always));
    // The chart quotes `image.mover.pullPolicy`; an explicit "" keeps
    // meaning "unset" like every other empty-rendered env value.
    assert_eq!(resolve(&["--mover-pull-policy="]).mover_pull_policy, None);
}

#[test]
#[serial]
fn mover_image_pull_secrets_parse_from_the_chart_list() {
    // #579: the chart passes the merged global + top-level pull-secret
    // names as one comma-separated env value.
    let names = |cfg: ControllerConfig| -> Vec<String> {
        cfg.mover_image_pull_secrets
            .into_iter()
            .map(|r| r.name)
            .collect()
    };
    assert!(resolve(&[]).mover_image_pull_secrets.is_empty());
    assert!(
        resolve(&["--mover-image-pull-secrets="])
            .mover_image_pull_secrets
            .is_empty()
    );
    assert_eq!(
        names(resolve(&[
            "--mover-image-pull-secrets",
            " global-cred, local-cred,,global-cred "
        ])),
        vec!["global-cred", "local-cred"]
    );
}

#[test]
#[serial]
fn mover_image_pull_secrets_env_is_the_chart_contract() {
    assert_eq!(
        MOVER_IMAGE_PULL_SECRETS_ENV,
        "KOPIUR_MOVER_IMAGE_PULL_SECRETS"
    );
    // SAFETY: test-only, `#[serial]` like every other env-mutating test.
    unsafe { std::env::set_var(MOVER_IMAGE_PULL_SECRETS_ENV, "a,b") };
    let cfg = resolve(&[]);
    unsafe { std::env::remove_var(MOVER_IMAGE_PULL_SECRETS_ENV) };
    assert_eq!(cfg.mover_image_pull_secrets.len(), 2);
}

#[test]
#[serial]
fn pull_policy_rejects_garbage_with_an_actionable_message() {
    let err = parse(&["--mover-pull-policy", "Sometimes"])
        .resolve()
        .expect_err("garbage pull policy must not silently default");
    let msg = err.to_string();
    assert!(
        msg.contains("KOPIUR_MOVER_PULL_POLICY='Sometimes'"),
        "{msg}"
    );
    assert!(msg.contains("Always, IfNotPresent or Never"), "{msg}");
    assert!(msg.contains("unset it to infer the policy"), "{msg}");
}

#[test]
#[serial]
fn empty_typed_values_mean_unset_too() {
    // The chart can render ANY env var as "" (a nulled Helm value through
    // `| quote`); typed fields must treat that as unset — clap consults the
    // env before resolve()'s empty-string filter can run, so the tolerance
    // lives in the value parsers. Regression guard for the upgrade-breaking
    // "cannot parse integer from empty string" abort.
    let cfg = resolve(&[
        "--worker-threads=",
        "--http-addr=",
        "--streaming-lists=",
        "--webhook-tls-managed=",
        "--leader-elect=",
    ]);
    assert_eq!(cfg.worker_threads, DEFAULT_WORKER_THREADS);
    assert_eq!(cfg.http_addr, HTTP_ADDR.parse().unwrap());
    assert!(!cfg.streaming_lists);
    assert!(!cfg.webhook_tls_managed);
    assert_eq!(cfg.leader_election, None);
}
