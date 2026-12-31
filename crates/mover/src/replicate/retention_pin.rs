//! Prepare a repository's kopia policies before `snapshot migrate` writes into
//! it (#935).
//!
//! kopia applies retention during a migrate: every upload checkpoint, the first
//! one 45 minutes in, deletes the snapshots of that source which fall outside
//! the policy in effect in the DESTINATION. With kopia's defaults (keep-latest
//! 10, …) one slow snapshot is enough to lose copies made earlier. Kopiur's own
//! retention runs over `Snapshot` CRs and must be the only one that deletes, so
//! the six `keep-*` values are pinned to [`KOPIA_KEEP_MAX`] first.
//!
//! The pin goes on the exact `user@host:path` of each copied identity. That is
//! kopia's most specific scope, so no other policy can override it, and it
//! leaves the user's other sources in the destination alone: they may belong to
//! someone who relies on kopia's retention for them. (A backup pins `user@host`
//! instead, because Kopiur owns that whole identity.)
//!
//! kopia copies policies inside the migrate itself, which leaves no moment to
//! pin afterwards. So for `policies: copy`/`copyOverwrite` Kopiur copies them
//! here, and always migrates with `--no-policies`. A copied policy never brings
//! a `keep-*` value along, so there is no moment at which an imported retention
//! is in effect either.

use std::collections::{BTreeMap, BTreeSet};

use kopiur_kopia::{KopiaClient, KopiaError, PolicyEntry};
use serde_json::Value;
use tracing::{info, warn};

use crate::error::{KopiaOp, MoverError};
use crate::workspec::{KOPIA_KEEP_MAX, PolicyCopyModeSpec, retention_pin_policy};

use super::{IdentityTriple, triple_spec};

/// The retention values in a policy's JSON, under its `retention` object.
const KEEP_KEYS: [&str; 6] = [
    "keepLatest",
    "keepHourly",
    "keepDaily",
    "keepWeekly",
    "keepMonthly",
    "keepAnnual",
];

/// Defined policies as `kopia policy export` prints them, by target.
type Policies = BTreeMap<String, Value>;

/// Which source policies a copy mode covers, mirroring what `snapshot migrate`
/// does with `--all` and with `--sources`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyCopyScope {
    /// Every policy in the source repository, the global one included.
    AllPolicies,
    /// Only the policies defined at exactly the selected identities.
    SelectedIdentities,
}

/// Copy policies per `mode`, then pin retention for every `selected` identity.
/// Must succeed before the migrate starts.
pub async fn prepare_destination_policies(
    source: &KopiaClient,
    dest: &KopiaClient,
    mode: PolicyCopyModeSpec,
    scope: PolicyCopyScope,
    selected: &BTreeSet<IdentityTriple>,
) -> Result<(), MoverError> {
    if mode != PolicyCopyModeSpec::None {
        copy_policies(source, dest, mode, scope, selected).await?;
    }
    let defined = dest
        .policy_list()
        .await
        .map_err(op(KopiaOp::DestPolicyList))?;
    let targets = retention_pin_targets(&defined, selected);
    if targets.is_empty() {
        return Ok(());
    }
    for (user, host, path) in selected.iter().filter(|i| !can_hold_policy(&i.2)) {
        warn!(
            identity = %format!("{user}@{host}:{path}"),
            "kopia allows no policy on a path that ends in a slash; its retention is turned off \
             for every source of this user and host in the destination instead"
        );
    }
    dest.policy_set_many(&targets, &retention_pin_policy())
        .await
        .map_err(op(KopiaOp::DestRetentionPin))?;
    info!(
        targets = targets.len(),
        "turned off kopia's own retention for the copied identities"
    );
    Ok(())
}

async fn copy_policies(
    source: &KopiaClient,
    dest: &KopiaClient,
    mode: PolicyCopyModeSpec,
    scope: PolicyCopyScope,
    selected: &BTreeSet<IdentityTriple>,
) -> Result<(), MoverError> {
    let exported = source
        .policy_export()
        .await
        .map_err(op(KopiaOp::SourcePolicyExport))?;
    let existing = dest
        .policy_export()
        .await
        .map_err(op(KopiaOp::DestPolicyList))?;
    let copies = policies_to_copy(exported, &existing, mode, scope, selected);
    if copies.is_empty() {
        return Ok(());
    }
    dest.policy_import(&copies)
        .await
        .map_err(op(KopiaOp::DestPolicyImport))?;
    info!(
        copied = copies.len(),
        "copied kopia policies to the destination"
    );
    Ok(())
}

fn op(op: KopiaOp) -> impl Fn(KopiaError) -> MoverError {
    move |source| MoverError::Kopia { op, source }
}

/// The policies to store in the destination, in full. **Pure.**
///
/// - `copy` skips a target where the destination has settings of its own,
///   `copyOverwrite` replaces them. A policy that holds nothing but retention
///   does not count as such: it is usually Kopiur's own pin, and skipping it
///   would mean that switching from `none` to `copy` never copies anything.
/// - The `keep-*` values are never copied. Each target keeps the ones the
///   destination has there, pinned or not.
/// - A policy that would not change is left out, so a steady-state run writes
///   nothing.
pub fn policies_to_copy(
    source: Policies,
    dest: &Policies,
    mode: PolicyCopyModeSpec,
    scope: PolicyCopyScope,
    selected: &BTreeSet<IdentityTriple>,
) -> Policies {
    let selected: BTreeSet<String> = selected.iter().map(triple_spec).collect();
    source
        .into_iter()
        .filter(|(target, _)| match scope {
            PolicyCopyScope::AllPolicies => true,
            PolicyCopyScope::SelectedIdentities => selected.contains(target),
        })
        .filter(|(target, _)| match mode {
            PolicyCopyModeSpec::None => false,
            PolicyCopyModeSpec::Copy => !dest.get(target).is_some_and(has_own_settings),
            PolicyCopyModeSpec::CopyOverwrite => true,
        })
        .map(|(target, policy)| {
            let policy = with_retention_of(policy, dest.get(&target));
            (target, policy)
        })
        .filter(|(target, policy)| dest.get(target) != Some(policy))
        .collect()
}

/// `policy` with its `keep-*` values replaced by the ones `dest` has, if any.
fn with_retention_of(mut policy: Value, dest: Option<&Value>) -> Value {
    if let Some(retention) = policy.get_mut("retention").and_then(Value::as_object_mut) {
        retention.retain(|key, _| !KEEP_KEYS.contains(&key.as_str()));
    }
    let kept = dest.and_then(|d| d.get("retention")?.as_object());
    for (key, value) in kept.into_iter().flatten() {
        if KEEP_KEYS.contains(&key.as_str()) {
            policy["retention"][key] = value.clone();
        }
    }
    policy
}

/// Whether a policy sets anything besides `keep-*` values. kopia prints every
/// section it has, so an unset one is an empty object.
fn has_own_settings(policy: &Value) -> bool {
    fn sets_anything(v: &Value) -> bool {
        match v {
            Value::Object(fields) => fields.values().any(sets_anything),
            Value::Null => false,
            Value::Array(_) | Value::Bool(_) | Value::Number(_) | Value::String(_) => true,
        }
    }
    sets_anything(&with_retention_of(policy.clone(), None))
}

/// The policy targets that need the retention pin so that no snapshot of a
/// `selected` identity can expire. **Pure.** Empty once everything is pinned, so
/// a steady-state run writes nothing.
pub fn retention_pin_targets(
    defined: &[PolicyEntry],
    selected: &BTreeSet<IdentityTriple>,
) -> Vec<String> {
    let targets: BTreeSet<String> = selected
        .iter()
        .filter(|identity| !is_pinned(defined, identity))
        .map(pin_target)
        .collect();
    targets.into_iter().collect()
}

/// The scope to pin for one identity: its exact path. kopia refuses a policy on
/// a path with a trailing slash, though a snapshot can have one; those fall back
/// to `user@host`.
fn pin_target(identity: &IdentityTriple) -> String {
    let (user, host, path) = identity;
    if can_hold_policy(path) {
        triple_spec(identity)
    } else {
        format!("{user}@{host}")
    }
}

fn can_hold_policy(path: &str) -> bool {
    path == "/" || !path.ends_with(['/', '\\'])
}

/// Whether kopia already keeps everything for this identity: it is pinned at its
/// own path, or at `user@host` (what a Kopiur backup writes) with nothing more
/// specific in between that could override it.
fn is_pinned(defined: &[PolicyEntry], (user, host, path): &IdentityTriple) -> bool {
    let own: Vec<&PolicyEntry> = defined
        .iter()
        .filter(|p| p.target.user_name == *user && p.target.host == *host)
        .collect();
    // kopia can hold several manifests for one target (two clients writing at
    // once), and which one it applies is not ours to guess: all must be pinned.
    let pinned_at = |scope: &str| {
        let at: Vec<_> = own.iter().filter(|p| p.target.path == scope).collect();
        !at.is_empty() && at.iter().all(|p| all_pinned(p))
    };
    let overridden = || {
        own.iter()
            .filter(|p| covers_path(&p.target.path, path))
            .any(|p| p.no_parent || sets_other_retention(p))
    };
    pinned_at(path) || (pinned_at("") && !overridden())
}

fn all_pinned(p: &PolicyEntry) -> bool {
    p.retention.all().iter().all(|v| *v == Some(KOPIA_KEEP_MAX))
}

fn sets_other_retention(p: &PolicyEntry) -> bool {
    p.retention
        .all()
        .iter()
        .flatten()
        .any(|v| *v != KOPIA_KEEP_MAX)
}

/// Whether a policy at `policy_path` applies to a source at `path`: the same
/// path or a parent directory. Accepts both separators, since a repository can
/// hold snapshots taken on Windows.
fn covers_path(policy_path: &str, path: &str) -> bool {
    if policy_path.is_empty() {
        return false;
    }
    if policy_path == path {
        return true;
    }
    path.strip_prefix(policy_path.trim_end_matches(['/', '\\']))
        .is_some_and(|rest| rest.starts_with(['/', '\\']))
}
