//! Browsing a snapshot through one session pod.

use super::*;

/// The file the node-seed task writes into the backup source, byte for byte.
/// `crates/e2e/mise.toml` writes `printf "hello kopiur e2e\n"`.
const A_TXT: &[u8] = b"hello kopiur e2e\n";

/// Every live browse-session Job in the operator namespace, found by the exact
/// label the session builder stamps.
///
/// The selector is built from `kopiur_api::consts` rather than written out, because
/// a typo here is invisible in the worst possible way: a wrong key matches nothing,
/// so "exactly one session Job exists" reads as zero, and "the Job is gone" passes
/// while a mover pod is still holding the repository open. (That is not
/// hypothetical — the first draft of this file selected on `session=browse`, and
/// this suite's first real run against a cluster is what caught it.)
async fn session_jobs(client: &Client) -> Vec<Job> {
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let selector = format!("{SESSION_LABEL}={SESSION_BROWSE}");
    jobs.list(&ListParams::default().labels(&selector))
        .await
        .unwrap_or_else(|e| panic!("list browse session Jobs with selector {selector}: {e}"))
        .items
}

// --- scenario 3: browse, which is a pod exec -----------------------------------

/// The browse session lifecycle: the one path that reaches a pod.
///
/// Asserted in the order a user meets it — a `GET` that refuses to spend cluster
/// resources, a deliberate `POST` that starts exactly one Job, a listing, a
/// byte-exact download, and a `DELETE` that takes the pod away again.
#[tokio::test]
#[ignore = "requires the e2e harness (KOPIUR_E2E_UI=1 mise run //crates/e2e:test)"]
async fn console_browses_a_snapshot_through_one_session_pod() {
    let Some((client, ui)) = setup().await else {
        return;
    };
    let editor = Subject::editor();
    let base = format!("/api/v1/snapshots/{E2E_NAMESPACE}/{SNAPSHOT}");

    // Start from no session, whatever a previous attempt left behind (the e2e
    // nextest profile retries in place).
    for job in session_jobs(&client).await {
        let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
        let _ = jobs
            .delete(&job.name_any(), &DeleteParams::background())
            .await;
    }
    wait_until(
        "leftover browse session Jobs are gone",
        default_timeout(),
        poll_interval(),
        || async { Ok(session_jobs(&client).await.is_empty().then_some(())) },
    )
    .await
    .expect("a previous attempt's browse session should be reapable");

    // A GET never starts a session: creating a Job is a write to the cluster and a
    // real cost, so it takes a deliberate action.
    ui.send(UiRequest::get(&editor, format!("{base}/tree")))
        .await
        .expect("call /tree with no session running")
        .expect_status(409)
        .expect_problem("urn:kopiur:problem:session-required");
    assert!(
        session_jobs(&client).await.is_empty(),
        "GET …/tree created a browse session Job. A read must never start a mover pod — that \
         is the whole reason session creation is a separate POST."
    );

    // The deliberate action. 201 means the pod is already Ready, so the SPA's next
    // GET cannot arrive before the pod can serve it.
    let session: SessionInfo = ui
        .send(UiRequest::post(
            &editor,
            format!("{base}/session"),
            &serde_json::json!({}),
        ))
        .await
        .expect("POST …/session")
        .expect_status(201)
        .json();
    assert!(
        session.job.starts_with("kopiur-browse-"),
        "a session Job must be named kopiur-browse-* — the optional exec admission policy \
         narrows `pods/exec` by exactly that prefix, so a different name would silently \
         defeat it. Got {:?}",
        session.job
    );
    assert!(
        session.pod.is_some(),
        "POST …/session answers 201 only once it has resolved the pod it will exec into; \
         SessionInfo.pod was absent: {session:?}"
    );

    let jobs = session_jobs(&client).await;
    assert_eq!(
        jobs.len(),
        1,
        "exactly one browse session Job must exist after one POST …/session — a session is \
         keyed by repository and reused, so more than one means the pool's single-flight \
         attach is not holding. Jobs: {:?}",
        jobs.iter().map(ResourceExt::name_any).collect::<Vec<_>>()
    );

    // A second POST must ATTACH, not start a second pod.
    let reused: SessionInfo = ui
        .send(UiRequest::post(
            &editor,
            format!("{base}/session"),
            &serde_json::json!({}),
        ))
        .await
        .expect("POST …/session a second time")
        .expect_status(201)
        .json();
    assert!(
        reused.reused,
        "a second POST …/session must report reused=true; a fresh pod per browse tab would \
         multiply mover pods and repository connections. Got {reused:?}"
    );
    assert_eq!(
        session_jobs(&client).await.len(),
        1,
        "a second POST …/session started another Job"
    );

    // The listing. This is a real `pods/exec` of kopia, as the browsing user.
    let listing: DirListing = ui
        .send(UiRequest::get(&editor, format!("{base}/tree")))
        .await
        .expect("GET …/tree with a live session")
        .expect_status(200)
        .json();
    let entries: Vec<(&str, &EntryKind)> = listing
        .entries
        .iter()
        .map(|e| (e.name.as_str(), &e.kind))
        .collect();
    assert!(
        listing
            .entries
            .iter()
            .any(|e| e.name == "a.txt" && e.kind == EntryKind::File),
        "the snapshot root must list a.txt as a file — it is what the node-seed task wrote \
         into the backup source. Entries: {entries:?}"
    );
    assert!(
        listing
            .entries
            .iter()
            .any(|e| e.name == "sub" && e.kind == EntryKind::Dir),
        "the snapshot root must list sub as a directory. Entries: {entries:?}"
    );

    // The download. Byte-exact, because a browse that returns *nearly* the file is
    // a restore tool that silently corrupts.
    let download = ui
        .send(UiRequest::get(&editor, format!("{base}/file?path=a.txt")))
        .await
        .expect("GET …/file?path=a.txt")
        .expect_status(200)
        .expect_header("content-disposition", "attachment; filename*=UTF-8''a.txt");
    assert_eq!(
        download.body,
        A_TXT,
        "…/file?path=a.txt returned {:?}, not the {} bytes the node-seed task wrote",
        download.text(),
        A_TXT.len()
    );
    assert_eq!(
        download.header("content-length"),
        Some(A_TXT.len().to_string()),
        "…/file must declare Content-Length so the browser can show progress and detect a \
         truncated transfer; header was {:?}",
        download.header("content-length")
    );

    // Stopping the session takes the pod away — a browse that leaked a mover pod
    // per visit would hold a repository connection open forever.
    ui.send(UiRequest::delete(&editor, format!("{base}/session")))
        .await
        .expect("DELETE …/session")
        .expect_status(204);
    wait_until(
        "the browse session Job is deleted",
        default_timeout(),
        poll_interval(),
        || async { Ok(session_jobs(&client).await.is_empty().then_some(())) },
    )
    .await
    .expect("DELETE …/session must actually remove the Job, not just answer 204");

    // Idempotent: stopping an already-stopped session is the requested state.
    ui.send(UiRequest::delete(&editor, format!("{base}/session")))
        .await
        .expect("DELETE …/session again")
        .expect_status(204);
}
