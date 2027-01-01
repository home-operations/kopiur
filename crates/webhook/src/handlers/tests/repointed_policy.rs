//! Moving a policy with snapshots to a repository that records it under another
//! name.

use super::*;

const ACK: &str = "kopiur.home-operations.com/allow-identity-change";

fn server(mode: &str, username: &str) -> Value {
    json!({ "backend": { "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": username, "hostname": "cluster-a",
                   "passwordSecretRef": { "name": "login" } },
        "snapshotIdentity": mode,
    } } })
}

fn direct(bucket: &str) -> Value {
    json!({ "backend": { "s3": { "bucket": bucket, "endpoint": "s3.local" } },
            "encryption": { "passwordSecretRef": { "name": "pw" } } })
}

/// The API server holding these repositories in `billing`. Any other name is a 404,
/// except `broken`, which is a 500.
fn cluster() -> Client {
    let repositories = [
        ("nas", direct("a")),
        ("offsite", direct("b")),
        ("shared", server("PerPolicy", "kopiur")),
        ("login", server("Login", "kopiur")),
        ("login-too", server("Login", "kopiur")),
        ("other-login", server("Login", "backup")),
    ];
    kopiur_testkit::routed_client("billing", move |req| {
        let name = req.path.rsplit('/').next().unwrap_or_default();
        if !req.path.contains("/repositories/") {
            return (http::StatusCode::OK, json!({ "metadata": {}, "items": [] }));
        }
        if name == "broken" {
            return (
                http::StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                "kind": "Status", "apiVersion": "v1", "status": "Failure", "code": 500,
                "reason": "InternalError", "message": "down" }),
            );
        }
        match repositories.iter().find(|(n, _)| *n == name) {
            Some((_, spec)) => (
                http::StatusCode::OK,
                json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1",
                        "kind": "Repository",
                        "metadata": { "name": name, "namespace": "billing" }, "spec": spec }),
            ),
            None => (
                http::StatusCode::NOT_FOUND,
                kopiur_testkit::not_found_body(),
            ),
        }
    })
}

/// A policy writing to `repositories`: the single shape for one, a fan-out for more.
fn writes_to(repositories: &[&str]) -> Value {
    let refs: Vec<Value> = repositories.iter().map(|n| json!({ "name": n })).collect();
    let mut spec = json!({ "sources": [{ "pvc": { "name": "data" } }] });
    match refs.as_slice() {
        [one] => spec["repository"] = one.clone(),
        many => spec["repositories"] = json!(many),
    }
    spec
}

struct Edit<'a> {
    from: &'a [&'a str],
    to: &'a [&'a str],
    history: bool,
    ack: bool,
}

async fn admit(edit: Edit<'_>, client: Option<&Client>) -> AdmissionResponse {
    let own = json!({ "username": "pg", "hostname": "billing", "sourcePath": "/pvc/data" });
    let mut status = match edit.from {
        [_] => json!({ "resolved": { "identity": own } }),
        many => {
            let pins: Vec<Value> = many
                .iter()
                .map(|n| json!({ "repository": { "name": n }, "identity": own }))
                .collect();
            json!({ "resolved": { "repositories": pins } })
        }
    };
    if edit.history {
        status["lastSuccessfulSnapshot"] = json!("2026-06-19T00:00:00Z");
    }
    let mut review = Review::update(
        "SnapshotPolicy",
        "pg",
        Some("billing"),
        writes_to(edit.to),
        writes_to(edit.from),
    )
    .old_status(status);
    if edit.ack {
        review = review.annotations(json!({ ACK: "yes" }));
    }
    dispatch(&review.request(), client).await
}

fn edit<'a>(from: &'a [&'a str], to: &'a [&'a str]) -> Edit<'a> {
    Edit {
        from,
        to,
        history: true,
        ack: false,
    }
}

#[tokio::test]
async fn a_swap_that_renames_the_history_needs_the_acknowledgement() {
    let client = cluster();
    for (from, to, old, new) in [
        (&["nas"][..], &["login"][..], "nas", "login"),
        (&["login"], &["nas"], "login", "nas"),
        (&["shared"], &["login"], "shared", "login"),
        (&["login"], &["shared"], "login", "shared"),
        (&["login"], &["other-login"], "login", "other-login"),
        // One member of a fan-out replaced, and a single repository split up.
        (&["nas", "offsite"], &["nas", "login"], "offsite", "login"),
        (
            &["nas", "login"],
            &["nas", "other-login"],
            "login",
            "other-login",
        ),
        (&["nas"], &["offsite", "login"], "nas", "login"),
    ] {
        let what = format!("{from:?} to {to:?}");
        let denied = admit(edit(from, to), Some(&client)).await;
        assert!(!denied.allowed, "{what}");
        for needle in [
            format!("Repository/billing/{old} to Repository/billing/{new}"),
            ACK.to_string(),
        ] {
            assert!(
                denied.result.message.contains(&needle),
                "{what}: {needle} not in {}",
                denied.result.message
            );
        }
        let acked = admit(
            Edit {
                ack: true,
                ..edit(from, to)
            },
            Some(&client),
        )
        .await;
        assert!(acked.allowed, "{what}: {}", acked.result.message);
        let warnings = acked.warnings.unwrap_or_default();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("identity change acknowledged")),
            "{what}: {warnings:?}"
        );
        let fresh = admit(
            Edit {
                history: false,
                ..edit(from, to)
            },
            Some(&client),
        )
        .await;
        assert!(fresh.allowed, "{what}: {}", fresh.result.message);
        assert_eq!(fresh.warnings, None, "{what}");
    }
}

/// The names stay the same, or nothing was replaced. The fan-out's own warning about
/// a removed repository is unchanged.
#[tokio::test]
async fn other_repository_edits_stay_as_they_were() {
    let client = cluster();
    for (from, to, warns) in [
        (&["nas"][..], &["offsite"][..], false),
        (&["nas"], &["shared"], false),
        (&["shared"], &["nas"], false),
        (&["login"], &["login-too"], false),
        // Added.
        (&["nas"], &["nas", "login"], false),
        (&["nas", "offsite"], &["nas", "offsite", "login"], false),
        // Removed.
        (&["nas", "login"], &["nas"], true),
        (&["nas", "offsite", "login"], &["nas", "offsite"], true),
        // Replaced, and one of the replaced ones used the same name.
        (&["nas", "login"], &["offsite", "login-too"], true),
    ] {
        let resp = admit(edit(from, to), Some(&client)).await;
        assert!(resp.allowed, "{from:?} to {to:?}: {}", resp.result.message);
        let warnings = resp.warnings.unwrap_or_default();
        assert_eq!(
            warnings.len(),
            usize::from(warns),
            "{from:?} to {to:?}: {warnings:?}"
        );
        assert!(
            warnings.iter().all(|w| w.contains("this edit removes")),
            "{from:?} to {to:?}: {warnings:?}"
        );
    }
}

/// Like the rest of the guard, it cannot deny on what it cannot see.
#[tokio::test]
async fn an_unreadable_repository_is_a_warning() {
    let client = cluster();
    for (from, to, unread) in [
        ("gone", "nas", "gone"),
        ("nas", "gone", "gone"),
        ("broken", "login", "broken"),
        ("login", "broken", "broken"),
    ] {
        let resp = admit(edit(&[from], &[to]), Some(&client)).await;
        assert!(resp.allowed, "{from} to {to}: {}", resp.result.message);
        let warnings = resp.warnings.unwrap_or_default();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains(&format!("Repository/billing/{unread} could not be read"))),
            "{from} to {to}: {warnings:?}"
        );
    }
    let blind = admit(edit(&["nas"], &["login"]), None).await;
    assert!(blind.allowed, "{}", blind.result.message);
    assert!(
        blind
            .warnings
            .unwrap_or_default()
            .iter()
            .any(|w| w.contains("could not be read")),
        "no client"
    );
}
