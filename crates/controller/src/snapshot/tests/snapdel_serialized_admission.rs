//! The delete-batch gate LISTs and decides inside one critical section per
//! repository (#892), so a newer LIST cannot retire a created wave's
//! reservation while an older LIST that predates the wave's Job is in flight.

use super::*;

use kopiur_testkit::{StalledJobList, stalled_job_list_client};

use crate::consts::DELETE_MEMBERS_ANNOTATION;
use crate::pool::DeleteVerdict;

const JOB_NS: &str = "kopiur-system";

fn batch_job(name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": name, "namespace": JOB_NS,
            "annotations": { DELETE_MEMBERS_ANNOTATION: format!("uid-{name}") },
        },
        "spec": { "template": { "spec": { "containers": [], "restartPolicy": "Never" } } },
    })
}

async fn until_stalled(lists: &StalledJobList) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !lists.is_stalled() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("B's LIST reaches the apiserver");
}

/// One wave's gate call against repository `repo_name`.
async fn admit_wave(ctx: &Context, repo_name: &str, wave: &str) -> DeleteVerdict {
    let mut repo = resolved_s3_repo();
    repo.owner_ref.name = repo_name.into();
    admit_batch(ctx, JOB_NS, &repo.repository_ref(), &repo, wave)
        .await
        .expect("the gate runs")
}

/// The three-party interleaving, with the default cap of one batch per
/// repository: wave B's LIST is issued and held back; wave A is admitted and
/// creates its Job; wave C's fresh LIST shows that Job and retires A's
/// reservation; then B's LIST answers with the Jobs that existed when it was
/// issued (none). Unserialized, B is admitted beside A.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_newer_batch_list_cannot_blind_an_older_one_in_flight() {
    let (client, lists) = stalled_job_list_client(JOB_NS);
    let ctx = Arc::new(Context::test_context(client));
    let b = tokio::spawn({
        let ctx = Arc::clone(&ctx);
        async move { admit_wave(&ctx, "nas", "wave-b").await }
    });
    until_stalled(&lists).await;
    let mut a_then_c = tokio::spawn({
        let (ctx, jobs) = (Arc::clone(&ctx), lists.clone());
        async move {
            let a = admit_wave(&ctx, "nas", "wave-a").await;
            if let DeleteVerdict::Admit(reservation) = &a {
                jobs.add_job(batch_job("wave-a"));
                reservation.created();
            }
            let c = admit_wave(&ctx, "nas", "wave-c").await;
            (a, c)
        }
    });
    // Unserialized, A and C finish within this (which is the bug); serialized,
    // they are waiting on B and it elapses.
    let early = tokio::time::timeout(Duration::from_millis(300), &mut a_then_c).await;
    lists.release();
    let b = b.await.expect("B's gate returns");
    let (a, c) = match early {
        Ok(done) => done.expect("A and C return"),
        Err(_) => a_then_c.await.expect("A and C return"),
    };
    let admitted = [&a, &b, &c]
        .iter()
        .filter(|v| matches!(v, DeleteVerdict::Admit(_)))
        .count();
    assert_eq!(admitted, 1, "one batch at a time: {a:?} / {b:?} / {c:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_waves_of_two_repositories_do_not_wait_on_each_other() {
    let (client, lists) = stalled_job_list_client(JOB_NS);
    let ctx = Arc::new(Context::test_context(client));
    let b = tokio::spawn({
        let ctx = Arc::clone(&ctx);
        async move { admit_wave(&ctx, "nas", "wave-b").await }
    });
    until_stalled(&lists).await;
    let other = tokio::time::timeout(
        Duration::from_secs(10),
        admit_wave(&ctx, "offsite", "wave-d"),
    )
    .await
    .expect("another repository's wave is not held behind this one's LIST");
    assert!(matches!(other, DeleteVerdict::Admit(_)), "{other:?}");
    assert!(
        !b.is_finished(),
        "the first repository's LIST is still held back"
    );
    lists.release();
    assert!(matches!(b.await.expect("joins"), DeleteVerdict::Admit(_)));
}

#[test]
fn only_finished_batch_jobs_are_reported_to_the_ledger() {
    use crate::snapshot::batch::{BatchJobState, BatchJobView};
    let view = |name: &str, state| BatchJobView {
        name: name.into(),
        members: vec!["u".into()],
        state,
        terminal_at: None,
    };
    let keys = finished_batch_job_keys(
        JOB_NS,
        &[
            view("live", BatchJobState::Live),
            view("done", BatchJobState::Succeeded),
            view("failed", BatchJobState::Failed),
        ],
    );
    assert_eq!(
        keys.into_iter().collect::<Vec<_>>(),
        [format!("{JOB_NS}/done"), format!("{JOB_NS}/failed"),]
    );
}
