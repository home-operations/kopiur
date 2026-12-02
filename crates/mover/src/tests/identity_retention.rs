//! The identity-scope retention pin (`KOPIA_KEEP_MAX`) is mandatory (M0b).

use super::*;

// --- M0b: identity-scope retention pin (KOPIA_KEEP_MAX) is mandatory ---

#[test]
fn identity_retention_policy_pins_ignore_identical_snapshots_off() {
    // #351. kopia's own default is already `false`, but UNSET inherits — and
    // a repository's global policy or a third-party `extraArgs` can set it
    // `true` out of band, at which point kopia writes no manifest for an
    // unchanged source and the Snapshot CR that expected to own one owns
    // nothing. The pin makes that unreachable for any policy that did not
    // explicitly opt in.
    let p = identity_retention_policy(None);
    assert_eq!(p.ignore_identical_snapshots, Some(false));

    // A user identity policy must not be able to lift the pin: only the
    // more specific PATH scope (from `files.ignoreIdenticalSnapshots`) may.
    let user = kopiur_kopia::PolicyArgs {
        ignore_identical_snapshots: Some(true),
        max_parallel_snapshots: Some(kopiur_kopia::PolicyInt::Set(4)),
        ..Default::default()
    };
    let p = identity_retention_policy(Some(user));
    assert_eq!(p.ignore_identical_snapshots, Some(false));
    assert_eq!(
        p.max_parallel_snapshots,
        Some(kopiur_kopia::PolicyInt::Set(4))
    );
}

#[test]
fn identity_retention_policy_always_pins_keep_max_with_no_user_policy() {
    let p = identity_retention_policy(None);
    assert_eq!(p.keep_latest, Some(KOPIA_KEEP_MAX));
    assert_eq!(p.keep_hourly, Some(KOPIA_KEEP_MAX));
    assert_eq!(p.keep_daily, Some(KOPIA_KEEP_MAX));
    assert_eq!(p.keep_weekly, Some(KOPIA_KEEP_MAX));
    assert_eq!(p.keep_monthly, Some(KOPIA_KEEP_MAX));
    assert_eq!(p.keep_annual, Some(KOPIA_KEEP_MAX));
    // #681: unset is written as an explicit reset, never omitted. The
    // identity scope is not replaced, so an omitted flag would keep a
    // `maxParallelSnapshots` an earlier spec stored there.
    assert_eq!(
        p.max_parallel_snapshots,
        Some(kopiur_kopia::PolicyInt::Inherit)
    );
}

#[test]
fn identity_retention_policy_folds_in_user_max_parallel_snapshots() {
    // The one user knob kopia allows only at identity/global scope
    // (`split_policy_scopes`) rides alongside the mandatory pin, not
    // instead of it.
    let user = kopiur_kopia::PolicyArgs {
        max_parallel_snapshots: Some(kopiur_kopia::PolicyInt::Set(3)),
        ..Default::default()
    };
    let p = identity_retention_policy(Some(user));
    assert_eq!(p.keep_latest, Some(KOPIA_KEEP_MAX));
    assert_eq!(p.keep_annual, Some(KOPIA_KEEP_MAX));
    assert_eq!(
        p.max_parallel_snapshots,
        Some(kopiur_kopia::PolicyInt::Set(3))
    );
}
