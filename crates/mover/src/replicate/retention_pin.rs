//! Prepare a repository's kopia policies before `snapshot migrate` writes into
//! it (#935).
//!
//! kopia applies retention during a migrate: every upload checkpoint, the first
//! one 45 minutes in, deletes the snapshots of that source which fall outside
//! the policy in effect in the DESTINATION. With kopia's defaults (keep-latest
//! 10, …) one slow snapshot is enough to lose copies made earlier. Kopiur's own
//! retention runs over `Snapshot` CRs and must be the only one that deletes, so
//! the six `keep-*` values are pinned to [`KOPIA_KEEP_MAX`] first, the same pin
//! a backup writes before `snapshot create`.
//!
//! Copied policies (`policies: copy`/`copyOverwrite`) can bring retention along.
//! kopia copies them inside the migrate itself, which leaves no moment to pin
//! afterwards, so Kopiur copies them here, then pins, then migrates with
//! `--no-policies`.

use std::collections::{BTreeMap, BTreeSet};

use kopiur_kopia::{KopiaClient, KopiaError, PolicyEntry};
use tracing::info;

use crate::error::{KopiaOp, MoverError};
use crate::workspec::{KOPIA_KEEP_MAX, PolicyCopyModeSpec, retention_pin_policy};

use super::{IdentityTriple, triple_spec};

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
    let mut defined = list_policies(dest).await?;
    if mode != PolicyCopyModeSpec::None {
        let exported = source
            .policy_export()
            .await
            .map_err(op(KopiaOp::SourcePolicyExport))?;
        let copies = policies_to_copy(exported, &defined, mode, scope, selected);
        if !copies.is_empty() {
            dest.policy_import(&copies)
                .await
                .map_err(op(KopiaOp::DestPolicyImport))?;
            info!(
                copied = copies.len(),
                "copied kopia policies to the destination"
            );
            defined = list_policies(dest).await?;
        }
    }
    let targets = retention_pin_targets(&defined, selected);
    if targets.is_empty() {
        return Ok(());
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

fn op(op: KopiaOp) -> impl Fn(KopiaError) -> MoverError {
    move |source| MoverError::Kopia { op, source }
}

async fn list_policies(dest: &KopiaClient) -> Result<Vec<PolicyEntry>, MoverError> {
    dest.policy_list()
        .await
        .map_err(op(KopiaOp::DestPolicyList))
}

/// The source policies to store in the destination. **Pure.** `copy` keeps a
/// policy the destination already defines at the same target, `copyOverwrite`
/// replaces it.
pub fn policies_to_copy(
    exported: BTreeMap<String, serde_json::Value>,
    defined_on_dest: &[PolicyEntry],
    mode: PolicyCopyModeSpec,
    scope: PolicyCopyScope,
    selected: &BTreeSet<IdentityTriple>,
) -> BTreeMap<String, serde_json::Value> {
    let existing: BTreeSet<String> = defined_on_dest
        .iter()
        .map(PolicyEntry::target_spec)
        .collect();
    let selected: BTreeSet<String> = selected.iter().map(triple_spec).collect();
    exported
        .into_iter()
        .filter(|(target, _)| match scope {
            PolicyCopyScope::AllPolicies => true,
            PolicyCopyScope::SelectedIdentities => selected.contains(target),
        })
        .filter(|(target, _)| match mode {
            PolicyCopyModeSpec::None => false,
            PolicyCopyModeSpec::Copy => !existing.contains(target),
            PolicyCopyModeSpec::CopyOverwrite => true,
        })
        .collect()
}

/// The policy targets that need the retention pin so that no snapshot of a
/// `selected` identity can expire. **Pure.** Empty once everything is pinned, so
/// a steady-state run writes nothing.
///
/// - `user@host` of every selected identity, unless all six values are pinned
///   there already. Paths, hosts and the global policy inherit or lose to it.
/// - A more specific policy, at the identity's path or a parent directory, that
///   defines a `keep-*` value of its own: it would win over the pin above.
pub fn retention_pin_targets(
    defined: &[PolicyEntry],
    selected: &BTreeSet<IdentityTriple>,
) -> Vec<String> {
    let mut targets = BTreeSet::new();
    for (user, host, path) in selected {
        let own = |p: &&PolicyEntry| p.target.user_name == *user && p.target.host == *host;
        // kopia can hold several manifests for one target (two clients writing at
        // once), and which one it applies is not ours to guess: all must be pinned.
        let mut at_identity = defined
            .iter()
            .filter(own)
            .filter(|p| p.target.path.is_empty())
            .peekable();
        let pinned = at_identity.peek().is_some()
            && at_identity.all(|p| p.retention.all().iter().all(|v| *v == Some(KOPIA_KEEP_MAX)));
        if !pinned {
            targets.insert(format!("{user}@{host}"));
        }
        targets.extend(
            defined
                .iter()
                .filter(own)
                .filter(|p| covers_path(&p.target.path, path))
                .filter(|p| {
                    p.retention
                        .all()
                        .iter()
                        .flatten()
                        .any(|v| *v != KOPIA_KEEP_MAX)
                })
                .map(PolicyEntry::target_spec),
        );
    }
    targets.into_iter().collect()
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
