//! **Pure** post-pass over every translated ReplicationSource: VolSync's
//! common "one scheduled + one manual ReplicationSource per PVC" pattern
//! (VolSync forbids a trigger carrying both) becomes ONE `SnapshotPolicy`
//! carrying `spec.trigger.manual` plus one `SnapshotSchedule` — not two
//! policies backing up the same PVC into two parallel snapshot histories.
//!
//! The merge only happens when it loses nothing: the two translated policies
//! must be identical apart from the parts that are per-source by construction
//! (`trigger`, `identity`, `sources[].sourcePathOverride`) and must come from
//! the same mover + repository Secret (the caller's `key`). Anything else is
//! left as two policies and reported `Unmappable`, naming what differs and how
//! to merge by hand.

use serde_json::Value;

use super::{Disposition, FieldNote, Translation};

/// One translated ReplicationSource, as the merge sees it. `key` is the
/// caller's "same repository + credentials" discriminator (the CLI passes the
/// mover kind and the repository Secret name); two sources merge only when
/// their keys are equal.
#[derive(Debug)]
pub struct SourceUnit<K> {
    /// The ReplicationSource name (= its translated policy's name).
    pub name: String,
    /// Its namespace.
    pub namespace: String,
    /// The same-repository discriminator.
    pub key: K,
    /// Its translation, edited in place by [`merge_manual_companions`].
    pub translation: Translation,
}

/// How a translated source is triggered. Closed: a source that is both (VolSync
/// rejects that) or neither is [`Role::Other`] and never merges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// Emits a `SnapshotSchedule` and no policy trigger.
    Scheduled,
    /// Emits a policy `trigger.manual` and no `SnapshotSchedule`.
    Manual,
    /// Anything else.
    Other,
}

fn policy(t: &Translation) -> Option<&Value> {
    t.objects.iter().find(|o| o["kind"] == "SnapshotPolicy")
}

fn role(t: &Translation) -> Role {
    let scheduled = t.objects.iter().any(|o| o["kind"] == "SnapshotSchedule");
    let manual = policy(t).is_some_and(|p| p["spec"]["trigger"]["manual"].is_string());
    match (scheduled, manual) {
        (true, false) => Role::Scheduled,
        (false, true) => Role::Manual,
        (true, true) | (false, false) => Role::Other,
    }
}

fn source_pvc(t: &Translation) -> Option<String> {
    policy(t)?["spec"]["sources"][0]["pvc"]["name"]
        .as_str()
        .map(str::to_string)
}

/// A policy spec with the per-source parts removed, for the compatibility
/// comparison.
fn comparable(spec: &Value) -> Value {
    let mut spec = spec.clone();
    if let Some(obj) = spec.as_object_mut() {
        obj.remove("trigger");
        obj.remove("identity");
    }
    if let Some(sources) = spec["sources"].as_array_mut() {
        for s in sources.iter_mut().filter_map(Value::as_object_mut) {
            s.remove("sourcePathOverride");
        }
    }
    spec
}

/// The top-level spec fields on which two comparable specs differ, sorted.
fn differing_fields(a: &Value, b: &Value) -> Vec<String> {
    let empty = serde_json::Map::new();
    let (a, b) = (
        a.as_object().unwrap_or(&empty),
        b.as_object().unwrap_or(&empty),
    );
    let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .filter(|k| a.get(*k) != b.get(*k))
        .map(|k| format!("spec.{k}"))
        .collect()
}

/// Merge every `(namespace, sourcePVC)` group of exactly one scheduled and one
/// manual-only source (see the module docs). The scheduled source's policy
/// gains the manual one's `spec.trigger`; the manual source's objects are
/// dropped and its `spec.trigger.manual` note says where the token went. An
/// incompatible pair is left untouched and its manual source gets an
/// `Unmappable` note. Every other source is unchanged.
pub fn merge_manual_companions<K: PartialEq>(units: &mut [SourceUnit<K>]) {
    let mut seen: Vec<(String, String)> = Vec::new();
    for i in 0..units.len() {
        let Some(pvc) = source_pvc(&units[i].translation) else {
            continue;
        };
        let group_key = (units[i].namespace.clone(), pvc.clone());
        if seen.contains(&group_key) {
            continue;
        }
        seen.push(group_key.clone());
        let members: Vec<usize> = (0..units.len())
            .filter(|&j| {
                units[j].namespace == group_key.0
                    && source_pvc(&units[j].translation).as_deref() == Some(pvc.as_str())
            })
            .collect();
        let [a, b] = members.as_slice() else { continue };
        let (sched, manual) = match (role(&units[*a].translation), role(&units[*b].translation)) {
            (Role::Scheduled, Role::Manual) => (*a, *b),
            (Role::Manual, Role::Scheduled) => (*b, *a),
            (Role::Scheduled | Role::Manual | Role::Other, _) => continue,
        };
        merge_pair(units, sched, manual, &pvc);
    }
}

fn merge_pair<K: PartialEq>(units: &mut [SourceUnit<K>], sched: usize, manual: usize, pvc: &str) {
    let (s_name, m_name) = (units[sched].name.clone(), units[manual].name.clone());
    let s_spec = policy(&units[sched].translation)
        .map(|p| p["spec"].clone())
        .unwrap_or_default();
    let m_spec = policy(&units[manual].translation)
        .map(|p| p["spec"].clone())
        .unwrap_or_default();
    let mut differs = differing_fields(&comparable(&s_spec), &comparable(&m_spec));
    if units[sched].key != units[manual].key {
        differs.insert(0, "the VolSync mover / repository Secret".to_string());
    }
    const FIELD: &str = "spec.trigger.manual";
    let m = &mut units[manual].translation;
    m.notes.retain(|n| n.field != FIELD);
    if !differs.is_empty() {
        m.unmappable(
            FIELD,
            &format!(
                "ReplicationSources {s_name} (scheduled) and {m_name} (manual) both back up PVC \
                 {pvc}, but they differ in {}, so they were NOT merged and two SnapshotPolicies \
                 now back up that PVC. Fix: by hand, move this policy's spec.trigger onto \
                 SnapshotPolicy {s_name}, reconcile those differences, and delete SnapshotPolicy \
                 {m_name}",
                differs.join(", ")
            ),
        );
        return;
    }
    let trigger = m_spec["trigger"].clone();
    let dropped = dropped_identity(&m_spec, &s_spec, &s_name);
    m.objects.clear();
    m.notes.push(FieldNote {
        field: FIELD.into(),
        disposition: Disposition::Mapped {
            to: format!(
                "SnapshotPolicy {s_name}.spec.trigger.manual (merged: {s_name} and {m_name} both \
                 back up PVC {pvc}, so one policy carries the trigger and the schedule; no \
                 SnapshotPolicy {m_name} is emitted{dropped})"
            ),
        },
    });
    let s = &mut units[sched].translation;
    if let Some(p) = s.objects.iter_mut().find(|o| o["kind"] == "SnapshotPolicy") {
        p["spec"]["trigger"] = trigger;
    }
    s.mapped(
        &format!("{FIELD} (from ReplicationSource {m_name})"),
        "SnapshotPolicy.spec.trigger.manual",
    );
}

/// The merged-away manual source's own `identity` / `sourcePathOverride` (the
/// fork-kopia mover pins both), when they differ from the merged policy's: a
/// clause saying they are dropped, so its existing snapshots — recorded under
/// that identity — are not adopted into the merged policy's history. Empty
/// when there is nothing to say (restic pins neither).
fn dropped_identity(manual: &Value, scheduled: &Value, s_name: &str) -> String {
    let mut parts = Vec::new();
    let identity = &manual["identity"];
    if identity.is_object() && *identity != scheduled["identity"] {
        let user = identity["username"].as_str().unwrap_or("?");
        let host = identity["hostname"].as_str().unwrap_or("?");
        parts.push(format!("identity {user}@{host}"));
    }
    let path = &manual["sources"][0]["sourcePathOverride"];
    if let Some(p) = path.as_str()
        && *path != scheduled["sources"][0]["sourcePathOverride"]
    {
        parts.push(format!("sourcePathOverride {p}"));
    }
    match parts.is_empty() {
        true => String::new(),
        false => format!(
            "; its own {} {} dropped, so snapshots it took under {} stay in the repository \
             but are not adopted into SnapshotPolicy {s_name}'s history",
            parts.join(" and "),
            if parts.len() == 1 { "is" } else { "are" },
            if parts.len() == 1 { "it" } else { "them" },
        ),
    }
}
