//! When a failed connect to a kopia server is tried again: at once when somebody changed
//! what it depends on, and with a growing pause when nobody did.

use serde_json::{Value, json};

use super::server::server_spec;
use super::server_lifecycle::{Cluster, both, failed, launched, pass, ready, status, succeeded};
use crate::repository::tests::fixtures;

const URL: &str = "https://kopia:51515";

fn no_job(secret: &'static str) -> Cluster {
    Cluster {
        secret,
        ..Cluster::default()
    }
}

/// A repository in `phase` whose connects have failed for a long time, the last one just
/// now and with `inputs`.
fn failing(phase: &str, inputs: Value) -> Value {
    ready(json!({ "phase": phase, "health": {
        "consecutiveProbeFailures": 9,
        "lastProbeAt": chrono::Utc::now().to_rfc3339(),
        "lastFailedConnect": inputs } }))
}

fn deletes_the_job(writes: &[(String, Value)]) -> bool {
    let mut lines = writes.iter().map(|(line, _)| line);
    lines.any(|l| l.starts_with("DELETE") && l.contains("/jobs/"))
}

/// The reference names the namespace `vault`, and a Secret `login` is there and in the
/// repository's own namespace. The Job reads its own, so that is the one to compare:
/// with the other, every finished Job would look outdated and be thrown away unread.
#[tokio::test]
async fn the_password_is_compared_with_the_one_the_job_reads() {
    let mut spec = server_spec();
    spec["backend"]["kopiaServer"]["login"]["passwordSecretRef"]["namespace"] = json!("vault");
    let cluster = |used| Cluster {
        secret: "1",
        vault: Some("9"),
        finished: Some((used, succeeded())),
        ..Cluster::default()
    };
    // A Repository's Job runs beside it, a ClusterRepository's beside the Secret.
    let namespaced = fixtures::namespaced(spec.clone(), json!({}));
    let clustered = fixtures::cluster(spec, json!({}));
    for (kind, writes, used) in [
        ("Repository", pass(&namespaced, cluster("1")).await, "1"),
        (
            "ClusterRepository",
            pass(&clustered, cluster("9")).await,
            "9",
        ),
    ] {
        assert!(!deletes_the_job(&writes), "{kind}: {writes:?}");
        let status = status(&writes);
        assert_eq!(status["phase"], "Ready", "{kind}");
        assert_eq!(status["resolvedCredentialVersion"], used, "{kind}");
    }
}

/// However long it has been failing, a corrected password does not wait.
#[tokio::test]
async fn a_long_streak_does_not_delay_a_corrected_password() {
    for phase in ["Degraded", "Failed", "Ready"] {
        // `1` worked once, `2` just failed.
        let state = failing(phase, json!({ "url": URL, "credentialVersion": "2" }));
        both(state.clone(), no_job("2"), |kind, writes| {
            assert!(
                launched(&writes).is_none(),
                "{kind} {phase}: nothing changed"
            );
        })
        .await;
        both(state, no_job("3"), |kind, writes| {
            assert!(launched(&writes).is_some(), "{kind} {phase}: {writes:?}");
        })
        .await;
    }
}

/// The old server is long gone, and the change of URL was just acknowledged.
#[tokio::test]
async fn a_long_streak_does_not_delay_an_acknowledged_url() {
    let key = kopiur_api::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION;
    for (tried, starts) in [("https://old:51515", true), (URL, false)] {
        let mut state = failing(
            "Degraded",
            json!({ "url": tried, "credentialVersion": "1" }),
        );
        state["uniqueId"] = json!("kopia-server:https://old:51515");
        let mut repo = fixtures::namespaced(server_spec(), state);
        repo.metadata.annotations = Some([(key.into(), URL.into())].into());
        let writes = pass(&repo, no_job("1")).await;
        assert_eq!(launched(&writes).is_some(), starts, "{tried}: {writes:?}");
    }
}

/// A changed Secret was followed a moment ago, and now the URL is acknowledged. While that
/// waited, the repository would stay `Ready` with a server nobody has connected to.
#[tokio::test]
async fn an_acknowledged_url_does_not_wait_for_an_earlier_early_connect() {
    let key = kopiur_api::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION;
    let old = json!({ "url": "https://old:51515", "credentialVersion": "1" });
    let same = json!({ "url": URL, "credentialVersion": "1" });
    for (phase, failed_with, starts) in [
        ("Ready", None, true),
        ("Ready", Some(&old), true),
        ("Degraded", Some(&old), true),
        ("Ready", Some(&same), false),
        ("Degraded", Some(&same), false),
    ] {
        let mut state = failing(phase, json!({}));
        state["health"]["lastFailedConnect"] = json!(failed_with);
        state["health"]["lastEarlyConnectAt"] = json!(chrono::Utc::now().to_rfc3339());
        state["uniqueId"] = json!("kopia-server:https://old:51515");
        let mut repo = fixtures::namespaced(server_spec(), state);
        repo.metadata.annotations = Some([(key.into(), URL.into())].into());
        // The Secret changed again as well, which is no way around the wait.
        for secret in ["1", "2"] {
            let writes = pass(&repo, no_job(secret)).await;
            let what = format!("{phase} {failed_with:?} {secret}: {writes:?}");
            assert_eq!(launched(&writes).is_some(), starts, "{what}");
            if starts && phase == "Ready" {
                assert_eq!(status(&writes)["phase"], "Initializing", "{what}");
            }
        }
    }
}

fn with_ca_bundle() -> Value {
    let mut spec = server_spec();
    spec["backend"]["kopiaServer"]["trust"] = json!({ "caBundle": { "name": "ca" } });
    spec
}

/// The certificate was renewed, and the new CA is in the ConfigMap now.
#[tokio::test]
async fn a_new_ca_bundle_is_tried_at_once() {
    let (old, new) = (pem("MTE="), pem("MjI="));
    let hash = kopiur_api::naming::wide_hash(old.trim());
    let inputs = json!({ "url": URL, "credentialVersion": "1", "caBundleHash": hash });
    for (ca, starts) in [(old, false), (new, true)] {
        let cluster = Cluster {
            ca: Some(ca),
            ..no_job("1")
        };
        let repo = fixtures::namespaced(with_ca_bundle(), failing("Degraded", inputs.clone()));
        let writes = pass(&repo, cluster.clone()).await;
        assert_eq!(launched(&writes).is_some(), starts, "{writes:?}");
        // Nor does the Job that failed with the old one block the way.
        let finished = Cluster {
            finished: Some(("1", failed("ServerCertificateUntrusted"))),
            stamped: json!({ crate::consts::BOOTSTRAP_CA_BUNDLE_HASH_ANNOTATION: hash }),
            ..cluster
        };
        let repo = fixtures::namespaced(with_ca_bundle(), failing("Failed", inputs.clone()));
        let writes = pass(&repo, finished).await;
        assert_eq!(deletes_the_job(&writes), starts, "{writes:?}");
    }
}

fn pem(body: &str) -> &'static str {
    let text = format!("-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----\n");
    Box::leak(text.into_boxed_str())
}

/// Every way a connect can fail notes what it was tried with: what the Job used, not
/// what is in the Secret by now. And one that works forgets it.
#[tokio::test]
async fn a_failed_connect_notes_what_it_was_tried_with() {
    let probing = ready(json!({ "health": { "lastProbeAt": "2026-01-01T00:00:00Z",
        "probeAttemptAt": chrono::Utc::now().to_rfc3339() } }));
    let degraded = ready(json!({ "phase": "Degraded" }));
    let noted = json!({ "url": URL, "credentialVersion": "1", "caBundleHash": null });
    for (state, class) in [
        (&probing, "RepositoryUnavailable"),
        (&probing, "ServerAccessDenied"),
        (&degraded, "RepositoryUnavailable"),
        (&degraded, "ServerAccessDenied"),
    ] {
        let cluster = Cluster {
            finished: Some(("1", failed(class))),
            ..no_job("1")
        };
        both(state.clone(), cluster, |kind, writes| {
            let health = &status(&writes)["health"];
            assert_eq!(health["lastFailedConnect"], noted, "{kind} {class}");
        })
        .await;
    }
    let works = Cluster {
        finished: Some(("1", succeeded())),
        ..no_job("1")
    };
    let failing = failing("Degraded", json!({ "url": URL, "credentialVersion": "1" }));
    both(failing, works, |kind, writes| {
        let status = status(&writes);
        let health = status["health"].as_object().expect("health");
        assert_eq!(
            health.get("lastFailedConnect"),
            Some(&Value::Null),
            "{kind}"
        );
    })
    .await;
}
