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
//! instead, because Kopiur owns that whole identity.) Where kopia cannot store
//! that scope the pin goes one wider, and if an identity is still exposed after
//! that, the run stops before it copies anything.
//!
//! kopia copies policies inside the migrate itself, which leaves no moment to
//! pin afterwards. So for `policies: copy`/`copyOverwrite` Kopiur copies them
//! here, and always migrates with `--no-policies`. A copied policy never brings
//! a `keep-*` value along, so there is no moment at which an imported retention
//! is in effect either.

use std::collections::{BTreeMap, BTreeSet};

use kopiur_kopia::{DirectClient, DirectReadClient, KopiaError, MigrateSources, PolicyEntry};
use serde_json::Value;
use tracing::{info, warn};

use crate::error::{KopiaOp, MoverError, ReplicationError};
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

/// The longest list of identities passed on kopia's command line, in bytes. Linux takes
/// about 2 MiB for arguments and environment together.
const MAX_SOURCES_LEN: usize = 1 << 20;

/// What to tell `snapshot migrate` to copy: exactly the `selected` identities, which are
/// the ones [`prepare_destination_policies`] pinned. **Pure.**
///
/// Not `--all`, although the selection may hold everything the source listing showed:
/// kopia lists the source again, and a backup of a new identity that finished in between
/// would be copied unpinned.
///
/// `--all` remains for what the command line cannot carry: an identity kopia would read
/// as another one (see [`pin_target`]), or too many of them. A new identity can slip in
/// then. The next run pins it, and copies again what kopia deleted.
pub fn sources_to_migrate(selected: &BTreeSet<IdentityTriple>) -> MigrateSources {
    let named: Option<Vec<String>> = selected
        .iter()
        .map(|identity| {
            let exact = triple_spec(identity);
            let readable =
                pin_target(identity).as_ref() == Some(&exact) && is_absolute(&identity.2);
            readable.then_some(exact)
        })
        .collect();
    match named {
        Some(specs)
            if !specs.is_empty()
                && specs
                    .iter()
                    .map(|s| s.len() + "--sources  ".len())
                    .sum::<usize>()
                    <= MAX_SOURCES_LEN =>
        {
            MigrateSources::List(specs)
        }
        Some(_) | None => MigrateSources::All,
    }
}

/// Copy policies per `mode`, then pin retention for every `selected` identity.
/// Must succeed before the migrate starts.
pub async fn prepare_destination_policies(
    source: &DirectReadClient,
    dest: &DirectClient,
    mode: PolicyCopyModeSpec,
    scope: PolicyCopyScope,
    selected: &BTreeSet<IdentityTriple>,
) -> Result<(), MoverError> {
    if mode != PolicyCopyModeSpec::None {
        copy_policies(source, dest, mode, scope, selected).await?;
    }
    let plan = plan_pins(&list_policies(dest).await?, selected);
    if plan.is_empty() {
        return Ok(());
    }
    for (identity, target) in &plan.widened {
        warn!(
            %identity,
            %target,
            "kopia cannot hold a policy for exactly this source; turning its retention off for \
             the wider target in the destination instead"
        );
    }
    dest.policy_set_many(&plan.targets, &retention_pin_policy())
        .await
        .map_err(op(KopiaOp::DestRetentionPin))?;
    // Read back rather than trust the exit code: kopia parses each target from
    // one string and stores a misread one without complaint.
    let exposed: Vec<String> = {
        let defined = list_policies(dest).await?;
        selected
            .iter()
            .filter(|identity| !keeps_everything(&defined, identity))
            .map(triple_spec)
            .collect()
    };
    if !exposed.is_empty() {
        return Err(ReplicationError::RetentionNotPinned {
            count: exposed.len(),
            sample: exposed
                .into_iter()
                .take(crate::error::MISSING_SAMPLE_CAP)
                .collect::<Vec<_>>()
                .join(", "),
        }
        .into());
    }
    info!(
        targets = plan.targets.len(),
        "turned off kopia's own retention for the copied identities"
    );
    Ok(())
}

async fn list_policies(dest: &DirectClient) -> Result<Vec<PolicyEntry>, MoverError> {
    dest.policy_list()
        .await
        .map_err(op(KopiaOp::DestPolicyList))
}

async fn copy_policies(
    source: &DirectReadClient,
    dest: &DirectClient,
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
    let mut copies = policies_to_copy(exported, &existing, mode, scope, selected);
    copies.retain(|target, _| {
        let storable = imports_as_written(target);
        if !storable {
            warn!(
                %target,
                "not copying this kopia policy: `kopia policy import` would refuse it or store it \
                 for another target"
            );
        }
        storable
    });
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

/// Whether `kopia policy import` stores a policy under exactly the target its
/// export key names. **Pure.**
///
/// kopia parses the key again: everything before the first `@` is the user and
/// everything after the first `:` the path. A user such as `jon@example.com` or
/// a policy for one path on any user of a host comes out as another target, and
/// one path with a trailing slash makes it reject the whole import.
pub(super) fn imports_as_written(target: &str) -> bool {
    if target == "(global)" {
        return true;
    }
    let (owner, path) = match target.split_once(':') {
        Some((owner, path)) => (owner, Some(path)),
        None => (target, None),
    };
    let Some((user, host)) = owner.split_once('@') else {
        return false;
    };
    if host.contains('@') {
        return false;
    }
    match path {
        None => !host.is_empty(),
        Some(path) => !user.is_empty() && is_absolute(path) && can_hold_policy(path),
    }
}

/// A path as kopia records one. Anything else after the first `:` means that the
/// `:` belonged to the host or the user.
fn is_absolute(path: &str) -> bool {
    path.starts_with(['/', '\\']) || has_drive(path)
}

fn has_drive(path: &str) -> bool {
    path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic()
}

/// kopia refuses a policy on a path with a trailing slash, except a root.
fn can_hold_policy(path: &str) -> bool {
    let rest = if has_drive(path) { &path[2..] } else { path };
    rest.len() <= 1 || !rest.ends_with(['/', '\\'])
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

/// Where to write the retention pin so that no snapshot of the selected
/// identities can expire.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PinPlan {
    /// The policy targets to pin.
    pub targets: BTreeSet<String>,
    /// Identities whose target covers more than themselves, with that target.
    pub widened: Vec<(String, String)>,
    /// Identities no kopia policy target can name. They are left to the check
    /// after the write, which then fails the run.
    pub unreachable: Vec<String>,
}

impl PinPlan {
    /// Nothing to do: every identity is safe already.
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty() && self.unreachable.is_empty()
    }
}

/// Plan the pins for the `selected` identities that kopia would still expire
/// snapshots of. **Pure.** Empty once everything is pinned, so a steady-state run
/// writes nothing.
pub fn plan_pins(defined: &[PolicyEntry], selected: &BTreeSet<IdentityTriple>) -> PinPlan {
    let mut plan = PinPlan::default();
    for identity in selected.iter().filter(|i| !keeps_everything(defined, i)) {
        let exact = triple_spec(identity);
        match pin_target(identity) {
            Some(target) => {
                if target != exact {
                    plan.widened.push((exact, target.clone()));
                }
                plan.targets.insert(target);
            }
            None => plan.unreachable.push(exact),
        }
    }
    plan
}

/// The narrowest policy target kopia can store for one identity, or `None`.
///
/// kopia takes a target as one string and splits it at the first `@` and `:`, so
/// a username such as `jon@example.com` ends up as user `jon` on another host.
/// It also refuses a policy on a path with a trailing slash. Such sources can
/// exist, because a snapshot's identity is not parsed that way.
fn pin_target((user, host, path): &IdentityTriple) -> Option<String> {
    let plain_user = !user.contains(['@', ':']);
    let plain_host = !host.contains(':');
    if !user.is_empty() && !path.is_empty() && plain_user && plain_host && can_hold_policy(path) {
        Some(format!("{user}@{host}:{path}"))
    } else if host.is_empty() || !plain_host {
        None
    } else if plain_user {
        Some(format!("{user}@{host}"))
    } else {
        Some(format!("@{host}"))
    }
}

/// Whether kopia's retention, as it is in effect for this identity, never
/// deletes a snapshot. **Pure.** Merges the scopes the way kopia does: each
/// `keep-*` value comes from the most specific policy that sets it.
fn keeps_everything(defined: &[PolicyEntry], (user, host, path): &IdentityTriple) -> bool {
    let scopes = path_scopes(path)
        .into_iter()
        .map(|p| (user.as_str(), host.as_str(), p))
        .chain([
            (user.as_str(), host.as_str(), String::new()),
            ("", host.as_str(), String::new()),
            ("", "", String::new()),
        ]);
    let mut settled = [false; 6];
    for (user, host, path) in scopes {
        // kopia can hold several manifests for one target (two clients writing
        // at once), and which one it applies is not ours to guess: every one has
        // to agree.
        let here: Vec<&PolicyEntry> = defined
            .iter()
            .filter(|p| {
                p.target.user_name == user && p.target.host == host && p.target.path == path
            })
            .collect();
        if here.is_empty() {
            continue;
        }
        for (i, settled) in settled.iter_mut().enumerate().filter(|(_, s)| !**s) {
            let values = || here.iter().map(|p| p.retention.all()[i]);
            if values().flatten().any(|v| v != KOPIA_KEEP_MAX) {
                return false;
            }
            *settled = values().all(|v| v.is_some());
        }
        if settled.iter().all(|s| *s) {
            return true;
        }
        if here.iter().any(|p| p.no_parent) {
            return false;
        }
    }
    // Whatever is still open gets kopia's own default.
    false
}

/// The paths whose policies apply to a source at `path`, most specific first:
/// the path itself and every parent directory, as kopia walks them. A trailing
/// slash belongs to the path, so the parent of `/data/` is `/`, not `/data`.
/// Accepts both separators and drive letters, since a repository can hold
/// snapshots taken on Windows.
fn path_scopes(path: &str) -> Vec<String> {
    let mut scopes = Vec::new();
    let mut current = path.to_string();
    while !current.is_empty() {
        let parent = parent_path(&current);
        let done = parent == current;
        scopes.push(std::mem::replace(&mut current, parent));
        if done {
            break;
        }
    }
    scopes
}

fn parent_path(path: &str) -> String {
    let (drive, rest) = path.split_at(if has_drive(path) { 2 } else { 0 });
    let separators = ['/', '\\'];
    let trimmed = match rest.len() {
        0 | 1 => rest,
        _ => rest.strip_suffix(separators).unwrap_or(rest),
    };
    match trimmed.rfind(separators) {
        None => path.to_string(),
        Some(0) => format!("{drive}{}", &trimmed[..1]),
        Some(last) => format!("{drive}{}", &trimmed[..last]),
    }
}
