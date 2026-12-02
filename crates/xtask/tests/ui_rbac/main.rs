//! Tests for the generated `kopiur-ui` RBAC.
//!
//! These are the specification, not a description. `kopiur-ui` turns an HTTP
//! request into an *impersonated* apiserver call, so its own ServiceAccount is
//! the one identity in the system whose over-grant is silently catastrophic: a
//! ServiceAccount that may impersonate AND read Secrets is a ServiceAccount that
//! may read every repository credential as anyone. Every assertion below that
//! starts with `!` is therefore load-bearing — it asserts an ABSENCE, which is
//! the half of an RBAC review a human reader reliably skips.

use std::collections::BTreeSet;

use k8s_openapi::api::rbac::v1::{ClusterRole, PolicyRule, Role};
use xtask::artifact::{Artifact, RBAC_HEADER};
use xtask::rbac::{
    UI_AGGREGATE_LABEL, UiAnonymous, ui_browse_rules, ui_doctor_role_rules, ui_editor_rules,
    ui_rules, ui_viewer_rules,
};

mod generated_artifact;
mod human_roles;
mod service_account_role;

/// The nine Kopiur CRD plurals, as the UI cache and the viewer role see them.
const ALL_CRDS: &[&str] = &[
    "repositories",
    "snapshotpolicies",
    "snapshots",
    "snapshotschedules",
    "restores",
    "maintenances",
    "repositoryreplications",
    "snapshotreplications",
    "clusterrepositories",
];

/// The seven kinds a UI action PATCHes (suspend/resume, maintenance run,
/// replication run, catalog scan). Mirrors the probe table in
/// `crates/ui/src/api/me.rs` — if one side grows a kind, the other must too.
const PATCHED_CRDS: &[&str] = &[
    "snapshotpolicies",
    "snapshotschedules",
    "repositories",
    "clusterrepositories",
    "maintenances",
    "repositoryreplications",
    "snapshotreplications",
];

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

fn artifact<'a>(artifacts: &'a [Artifact], rel: &str) -> &'a Artifact {
    artifacts
        .iter()
        .find(|a| a.rel_path == rel)
        .unwrap_or_else(|| panic!("missing generated artifact {rel}"))
}

fn docs(content: &str) -> Vec<String> {
    let body = content.strip_prefix(RBAC_HEADER).unwrap_or(content);
    body.split("\n---\n").map(str::to_string).collect()
}

/// Every YAML document in a generated file, as an untyped value.
fn values(content: &str) -> Vec<serde_json::Value> {
    docs(content)
        .into_iter()
        .filter_map(|d| serde_saphyr::from_str::<serde_json::Value>(&d).ok())
        .collect()
}

fn doc_named(content: &str, kind: &str, name: &str) -> serde_json::Value {
    values(content)
        .into_iter()
        .find(|v| {
            v.get("kind").and_then(|k| k.as_str()) == Some(kind)
                && v.get("metadata")
                    .and_then(|m| m.get("name"))
                    .and_then(|n| n.as_str())
                    == Some(name)
        })
        .unwrap_or_else(|| panic!("no {kind} named {name} in the generated ui RBAC"))
}

fn clusterrole_named(content: &str, name: &str) -> ClusterRole {
    serde_json::from_value(doc_named(content, "ClusterRole", name))
        .unwrap_or_else(|e| panic!("ClusterRole {name} must parse: {e}"))
}

fn role_named(content: &str, name: &str) -> Role {
    serde_json::from_value(doc_named(content, "Role", name))
        .unwrap_or_else(|e| panic!("Role {name} must parse: {e}"))
}

/// Whether some rule grants `verb` on `(group, resource)`.
fn grants(rules: &[PolicyRule], group: &str, resource: &str, verb: &str) -> bool {
    rules.iter().any(|r| {
        r.api_groups
            .as_ref()
            .is_some_and(|g| g.iter().any(|x| x == group))
            && r.resources
                .as_ref()
                .is_some_and(|res| res.iter().any(|x| x == resource))
            && r.verbs.iter().any(|v| v == verb)
    })
}

/// Whether ANY rule mentions `(group, resource)` at all, whatever the verb.
/// Used for the absence assertions, where "mentioned at all" is already a bug.
fn mentions(rules: &[PolicyRule], group: &str, resource: &str) -> bool {
    rules.iter().any(|r| {
        r.api_groups
            .as_ref()
            .is_some_and(|g| g.iter().any(|x| x == group))
            && r.resources
                .as_ref()
                .is_some_and(|res| res.iter().any(|x| x == resource))
    })
}

/// Every resource string any rule names, for the `/*` sweep.
fn all_resources(rules: &[PolicyRule]) -> Vec<String> {
    rules
        .iter()
        .filter_map(|r| r.resources.clone())
        .flatten()
        .collect()
}

/// The `resourceNames` of the (single) rule naming `resource`.
fn names_for(rules: &[PolicyRule], resource: &str) -> Option<Vec<String>> {
    rules
        .iter()
        .find(|r| {
            r.resources
                .as_ref()
                .is_some_and(|res| res.iter().any(|x| x == resource))
        })
        .and_then(|r| r.resource_names.clone())
}

/// A rule reduced to its comparable parts: (apiGroups, resources, verbs,
/// resourceNames). Comparing whole SETS of these is what lets a test fail on a
/// WIDENED grant — a `contains`-style assertion never can.
type Shape = (Vec<String>, Vec<String>, Vec<String>, Vec<String>);

fn shape(r: &PolicyRule) -> Shape {
    (
        r.api_groups.clone().unwrap_or_default(),
        r.resources.clone().unwrap_or_default(),
        r.verbs.clone(),
        r.resource_names.clone().unwrap_or_default(),
    )
}

fn shapes(rules: &[PolicyRule]) -> BTreeSet<Shape> {
    rules.iter().map(shape).collect()
}
