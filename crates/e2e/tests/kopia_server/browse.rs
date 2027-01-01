//! The plugin against a repository behind a server: reading through a session pod, and
//! what its listings say.

use super::*;
use k8s_openapi::api::batch::v1::Job;
use kopiur_api::consts::SESSION_REPO_LABEL;
use kopiur_e2e::cli::{CliOutput, run_cli};

/// The server is trusted through its CA, so every command that is run in the session pod
/// has to know where the CA file is.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn browse_through_a_session() {
    let Some(scene) = Scene::new("br").await else {
        return;
    };
    let (repo, policy) = (scene.name("repo"), scene.name("policy"));
    let login = KopiaLogin::OwnIdentity;
    let backend = trusting_the_ca(backend(scene.server(), login, "Login"));
    scene.ready_repository(&repo, backend, json!({})).await;
    scene.policy(&policy, &repo, json!({})).await;
    let backup = scene.name("backup");
    scene.backup(&backup, &policy).await;

    let listing = ok(&["ls", &backup]);
    assert_says(&listing.stdout, &["random.bin", "sub"]);
    let (file, text) = NOTE;
    assert_eq!(ok(&["cat", &backup, file]).stdout, text);
    let target = std::env::temp_dir().join(scene.name("random.bin"));
    let path = target.to_str().expect("UTF-8");
    ok(&["download", &backup, "random.bin", path]);
    let downloaded = std::fs::read(&target).expect("downloaded file");
    let _ = std::fs::remove_file(&target);
    assert_eq!(downloaded.len(), 6_291_456);
    let sum = sha256sum_of_source(&scene).await;
    assert_eq!(sha256(&downloaded), sum, "random.bin");

    assert_eq!(
        running_sessions(&scene, &repo).await,
        1,
        "one for all of it"
    );
    ok(&["session", "end", &backup]);
    assert_eq!(running_sessions(&scene, &repo).await, 0, "the Job goes");

    // The policy's own name, and the one to look for on the server.
    let wide = ok(&["snapshots", "list", "-o", "wide"]).stdout;
    let recorded = format!("(recorded as {})", login_identity(login, &policy));
    assert_says(&wide, &[&policy_identity(&policy), &recorded]);
    let run = kopiur(&["maintenance", "run", "--repository", &repo]);
    assert!(!run.success, "{run:?}");
    assert_says(&run.stderr, &["server"]);
}

/// How many browse session Jobs `repo` has that are not being deleted.
async fn running_sessions(scene: &Scene, repo: &str) -> usize {
    let browse = ListParams::default().labels("kopiur.home-operations.com/session=browse");
    let jobs = scene.api::<Job>().list(&browse).await.expect("list Jobs");
    let of_repo = |j: &&Job| {
        let label = j.labels().get(SESSION_REPO_LABEL);
        label.is_some_and(|r| r.contains(repo)) && j.metadata.deletion_timestamp.is_none()
    };
    jobs.iter().filter(of_repo).count()
}

fn kopiur(args: &[&str]) -> CliOutput {
    let all: Vec<&str> = ["-n", E2E_NAMESPACE]
        .into_iter()
        .chain(args.iter().copied())
        .collect();
    run_cli(&all)
}

fn ok(args: &[&str]) -> CliOutput {
    let out = kopiur(args);
    assert!(out.success, "kopiur {args:?}: {out:?}");
    out
}

fn sha256(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The SHA-256 of `random.bin`, computed in the cluster from the source volume.
async fn sha256sum_of_source(scene: &Scene) -> String {
    let pod = scene.name("sum");
    let volumes = [(SOURCE_PVC, "/src")];
    scene
        .run_pod(&pod, "sha256sum /src/random.bin", &volumes)
        .await;
    let log = wait::pod_logs(&scene.client(), E2E_NAMESPACE, &pod)
        .await
        .expect("read the sum");
    let sum = log.split_whitespace().next().unwrap_or_default();
    sum.to_string()
}
