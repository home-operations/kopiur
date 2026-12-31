//! Whole operations through a kopia server, against a fake kopia that logs its argv.

use super::*;
use crate::flow::connect::prepare_connect;
use serde_json::{Value, json};

macro_rules! kopia_output {
    ($name:literal) => {
        include_str!(concat!("../../../kopia/tests/fixtures/server/", $name))
    };
}
pub(super) use kopia_output;

/// The runs' login. Its hostname reads like a cluster's, to catch a mix-up with the
/// hostname of a snapshot.
pub(super) fn server_repository() -> Value {
    json!({ "kopiaServer": {
        "url": "https://kopia:51515",
        "trust": { "systemRoots": {} },
        "login": { "username": "kopiur", "hostname": "home" },
        "snapshotIdentity": "PerPolicy",
        "mode": "ReadWrite",
    } })
}

pub(super) fn work_spec(operation: Value, repository: Value) -> MoverWorkSpec {
    serde_json::from_value(json!({
        "version": 1,
        "operation": operation,
        "identity": { "username": "app", "hostname": "ns", "sourcePath": "/data" },
        "repository": repository,
        "targetRef": {
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "Snapshot", "name": "n", "namespace": "ns",
        },
    }))
    .expect("work spec")
}

/// A fake kopia that logs its argv and answers like one logged in to a server.
pub(super) struct FakeServer {
    pub(super) shim: Shim,
    log: std::path::PathBuf,
}

impl FakeServer {
    /// `arms` are extra `case` arms, tried before the built-in answers.
    pub(super) fn new(arms: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("argv.log");
        let script = format!(
            r#"#!/bin/sh
echo "$*" >> "{log}"
case "$*" in
{arms}
  "repository status"*) cat <<'JSON'
{status}
JSON
    exit 0 ;;
  "snapshot list"*) echo '[]'; exit 0 ;;
  *) exit 0 ;;
esac
"#,
            log = log.display(),
            status = kopia_output!("status.json"),
        );
        Self {
            shim: kopiur_kopia::testutil::shim_in(dir, &script),
            log,
        }
    }

    /// An arm that makes every command starting with `command` fail with `stderr`.
    pub(super) fn failing(command: &str, stderr: &str) -> String {
        format!("  \"{command}\"*) cat >&2 <<'STDERR'\n{stderr}\nSTDERR\n    exit 1 ;;\n")
    }

    /// Every command kopia was run with, in order.
    pub(super) fn argv(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Run a generic operation the way `main` does.
    pub(super) async fn run(&self, spec: &MoverWorkSpec) -> (StatusUpdate, Result<()>) {
        let reporter = StatusReporter::log_only(spec.target_ref.clone());
        let connect = prepare_connect(spec);
        run_to_terminal(&self.shim.client(), spec, connect, &reporter, None).await
    }
}

fn snapshot() -> Value {
    json!({ "snapshot": { "sourcePath": "/data" } })
}

/// The verbs of the commands kopia was run with, the connect's flags aside.
fn verbs(argv: &[String]) -> Vec<String> {
    argv.iter()
        .map(|line| line.split(' ').take(2).collect::<Vec<_>>().join(" "))
        .collect()
}

#[tokio::test]
async fn a_snapshot_logs_in_and_records_the_policys_identity() {
    let created = include_str!("../../../kopia/tests/fixtures/snapshot_create.json");
    let kopia = FakeServer::new(&format!(
        "  \"snapshot create\"*) cat <<'JSON'\n{created}\nJSON\n    exit 0 ;;\n"
    ));
    let (_, outcome) = kopia.run(&work_spec(snapshot(), server_repository())).await;
    outcome.expect("the snapshot succeeds");
    let argv = kopia.argv();
    assert!(
        argv[0].starts_with(
            "repository connect server --url https://kopia:51515 --override-username=kopiur \
             --override-hostname=home"
        ) && !argv[0].contains("--readonly"),
        "{argv:#?}"
    );
    let create = argv.last().unwrap();
    assert!(
        create.starts_with("snapshot create") && create.contains("app@ns:/data"),
        "{create}"
    );
}

/// With a rule for snapshots but none for policies, `snapshot create` fails and still
/// leaves a snapshot behind, one more on every retry. The policy writes come first and
/// are refused too, so they have to stop the run.
#[tokio::test]
async fn a_refused_policy_write_stops_the_run_before_the_snapshot() {
    for refused in [
        "policy delete",
        "policy set app@ns:/data",
        "policy set app@ns ",
    ] {
        let kopia = FakeServer::new(&FakeServer::failing(
            refused,
            kopia_output!("policy_set_denied.txt"),
        ));
        let operation = json!({ "snapshot": {
            "sourcePath": "/data", "policy": { "compression": "zstd" },
        } });
        let (update, outcome) = kopia.run(&work_spec(operation, server_repository())).await;
        let err = outcome.expect_err("the policy was refused");
        assert_eq!(err.kopia_class(), KopiaErrorClass::ServerAccessDenied);
        assert_eq!(update.phase.as_deref(), Some("Failed"));
        let argv = kopia.argv();
        assert!(
            argv.last().unwrap().starts_with(refused.trim_end()),
            "{argv:#?}"
        );
        assert!(
            !verbs(&argv).contains(&"snapshot create".to_string()),
            "{argv:#?}"
        );
    }
}

/// The server carries writes out on a `--readonly` connection, so the mover must not
/// send any for a `mode: ReadOnly` repository.
#[tokio::test]
async fn a_read_only_repository_is_never_written() {
    let mut repository = server_repository();
    repository["kopiaServer"]["mode"] = json!("ReadOnly");
    for operation in [
        snapshot(),
        json!({ "snapshotDelete": { "snapshotId": "k1" } }),
        json!({ "snapshotDeleteBatch": { "items": [{ "snapshotId": "k1" }] } }),
        json!({ "snapshotPin": { "snapshotId": "k1", "pin": true } }),
    ] {
        let kopia = FakeServer::new("");
        let spec = work_spec(operation, repository.clone());
        let (_, outcome) = kopia.run(&spec).await;
        let message = outcome.expect_err("a write is refused").to_string();
        assert!(message.contains("the repository is read-only"), "{message}");
        let argv = kopia.argv();
        assert_eq!(verbs(&argv), ["repository connect"], "{argv:#?}");
        assert!(argv[0].contains("--readonly"), "{argv:#?}");
    }
}

#[tokio::test]
async fn a_restore_reads_through_a_read_only_login() {
    let kopia = FakeServer::new("");
    let dir = tempfile::tempdir().unwrap();
    let operation = json!({ "restore": {
        "source": { "snapshot": "k1" }, "targetPath": dir.path(),
    } });
    let (_, outcome) = kopia.run(&work_spec(operation, server_repository())).await;
    outcome.expect("the restore succeeds");
    let argv = kopia.argv();
    assert_eq!(verbs(&argv), ["repository connect", "snapshot restore"]);
    assert!(argv[0].contains("--readonly"), "{argv:#?}");
}

/// A cap that nothing would apply must not look applied.
#[tokio::test]
async fn a_throttle_is_refused_before_kopia_runs() {
    let mut spec = work_spec(snapshot(), server_repository());
    spec.throttle.upload_bytes_per_second = Some(1);
    let kopia = FakeServer::new("");
    let (update, outcome) = kopia.run(&spec).await;
    let message = outcome.expect_err("refused").to_string();
    assert!(message.contains("`throttle`"), "{message}");
    assert_eq!(
        update.failure.expect("reported").kopia_error_class,
        "UnsupportedOnServer"
    );
    assert_eq!(kopia.argv(), Vec::<String>::new());
}

#[tokio::test]
async fn an_unusable_ca_bundle_is_reported_before_kopia_runs() {
    let mut repository = server_repository();
    repository["kopiaServer"]["trust"] =
        json!({ "caBundle": { "file": "/nonexistent/ca.pem", "pem": "" } });
    let kopia = FakeServer::new("");
    let (update, outcome) = kopia.run(&work_spec(snapshot(), repository)).await;
    outcome.expect_err("no certificate in the bundle");
    let failure = update.failure.expect("reported");
    assert_eq!(failure.kopia_error_class, "ServerCertificateUntrusted");
    assert!(
        failure.message.contains("trust.caBundle"),
        "{}",
        failure.message
    );
    assert_eq!(kopia.argv(), Vec::<String>::new());
}

/// What the type system does for the flows, `dispatch` does for a spec built in memory,
/// which never went through the wire's own check.
#[tokio::test]
async fn dispatch_refuses_a_direct_only_operation() {
    let kopia = FakeServer::new("");
    let mut spec = work_spec(snapshot(), server_repository());
    spec.operation = serde_json::from_value(
        json!({ "maintenance": { "mode": "quick", "owner": "o", "takeoverPolicy": "Never" } }),
    )
    .unwrap();
    let cli = MoverCli::parse_from(["kopiur-mover"]);
    let connect = prepare_connect(&spec);
    let err = dispatch(&cli, &kopia.shim.client(), &spec, connect)
        .await
        .expect_err("maintenance needs the storage");
    assert!(err.to_string().starts_with("Maintenance needs"), "{err}");
    assert_eq!(kopia.argv(), Vec::<String>::new());
}

/// The session's commands are exec'd into its pod and find the login in kopia's config,
/// so it has to be there, and kopia has to be asked for `--readonly`.
#[tokio::test]
async fn a_browse_session_logs_in_read_only() {
    let kopia = FakeServer::new("");
    let spec = work_spec(
        json!({ "browseSession": { "ttlSeconds": 0 } }),
        server_repository(),
    );
    let cli = MoverCli::parse_from(["kopiur-mover"]);
    let connect = prepare_connect(&spec);
    // The marker goes to a path only a mover pod has, so off one the session ends there.
    if let Err(e) = dispatch(&cli, &kopia.shim.client(), &spec, connect).await {
        assert!(matches!(e, MoverError::ReadyMarkerWrite { .. }), "{e}");
    }
    let argv = kopia.argv();
    assert_eq!(verbs(&argv), ["repository connect"], "{argv:#?}");
    assert!(
        argv[0].starts_with("repository connect server") && argv[0].contains("--readonly"),
        "{argv:#?}"
    );
}
