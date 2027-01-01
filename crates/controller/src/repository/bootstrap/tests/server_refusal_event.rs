//! What the Event says when a kopia server refuses a repository that was in use.

use serde_json::{Value, json};

use super::server::server_spec;
use super::server_lifecycle::{Cluster, pass_with_events, ready};
use crate::repository::tests::fixtures;

/// The mover's message for `stderr`, framed as the mover frames it.
fn refused(class: &str, stderr: &str) -> Value {
    let message = format!(
        "repository connect failed (class {class}): kopia `repository connect server --url \
         https://kopia:51515 --server-cert-fingerprint {} --override-username=kopiur \
         --override-hostname=cluster-a --readonly` failed (exit code 1, class {class}): {stderr}",
        "cd".repeat(32)
    );
    json!({ "success": false, "failure": { "kopiaErrorClass": class, "message": message,
                                           "retryRecommended": false } })
}

/// The condition says what to do and the Event also what kopia saw: which certificate was
/// pinned and which one the server has.
#[tokio::test]
async fn a_refused_probe_keeps_kopias_words_in_the_event() {
    let probing = ready(json!({ "health": { "lastProbeAt": "2026-01-01T00:00:00Z",
        "probeAttemptAt": chrono::Utc::now().to_rfc3339() } }));
    let other_certificate =
        include_str!("../../../../../kopia/tests/fixtures/server/connect_wrong_fingerprint.txt");
    let wrong_password =
        include_str!("../../../../../kopia/tests/fixtures/server/connect_wrong_password.txt");
    let (pinned, served) = ("cd".repeat(32), "ab".repeat(32));
    for (class, stderr, advice, seen) in [
        (
            "ServerCertificateUntrusted",
            other_certificate,
            "update the fingerprint",
            [pinned.as_str(), served.as_str()],
        ),
        (
            "ServerAccessDenied",
            wrong_password,
            "password Secret",
            ["PermissionDenied", "access denied for"],
        ),
    ] {
        let cluster = Cluster {
            secret: "1",
            finished: Some(("1", refused(class, stderr))),
            ..Cluster::default()
        };
        let repo = fixtures::namespaced(server_spec(), probing.clone());
        let writes = pass_with_events(&repo, cluster).await;
        let notes = writes.iter().filter(|(line, _)| line.contains("/events"));
        let notes: Vec<&str> = notes
            .filter_map(|(_, body)| body["note"].as_str())
            .collect();
        let note = notes.iter().find(|n| n.contains("Last error: "));
        let note = note.unwrap_or_else(|| panic!("{class}: {notes:?}"));
        assert!(note.len() <= 1024, "{}", note.len());
        for part in [advice, seen[0], seen[1]] {
            assert!(note.contains(part), "{class}: {part}: {note}");
        }
    }
}
