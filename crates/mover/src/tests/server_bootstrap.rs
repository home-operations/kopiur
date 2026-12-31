//! Bootstrap through a kopia server: it logs in, reads and lists, and nothing else.

use super::server_runs::{FakeServer, kopia_output, server_repository, work_spec};
use super::*;
use crate::flow::bootstrap::server::run_server_bootstrap;
use crate::flow::connect::prepare_connect;
use kopiur_api::repository::ObservedRepositoryId;
use serde_json::{Value, json};

/// Run a bootstrap the way `main` does, and return its error.
async fn flow(kopia: &FakeServer, spec: &MoverWorkSpec) -> Result<()> {
    let Operation::BootstrapRepository(op) = &spec.operation else {
        panic!("a bootstrap")
    };
    let connect = prepare_connect(spec);
    run_bootstrap_flow(&kopia.shim.client(), spec, op, connect, None, None).await
}

/// The result the same bootstrap hands the controller.
async fn result(kopia: &FakeServer, spec: &MoverWorkSpec) -> BootstrapResult {
    let Operation::BootstrapRepository(op) = &spec.operation else {
        panic!("a bootstrap")
    };
    let workspec::RepositoryConnect::Server(server) = &spec.repository else {
        panic!("a server")
    };
    run_server_bootstrap(&kopia.shim.client(), spec, op, server).await
}

fn bootstrap(op: Value) -> MoverWorkSpec {
    work_spec(json!({ "bootstrapRepository": op }), server_repository())
}

/// Every command a server bootstrap may run. A deny list would miss the next verb.
fn assert_only_reads(argv: &[String]) {
    for line in argv {
        let allowed = [
            "repository connect server ",
            "repository status ",
            "snapshot list ",
        ];
        assert!(allowed.iter().any(|p| line.starts_with(p)), "{argv:#?}");
    }
    let all = argv.join("\n");
    for never in ["create", "throttle"] {
        assert!(!all.contains(never), "{never} in {argv:#?}");
    }
}

/// The guard for the worst case: a server that is down, untrusted or refusing must never
/// look like storage that has no repository yet.
#[tokio::test]
async fn a_failed_login_never_creates_and_keeps_its_class() {
    for (stderr, class) in [
        (
            kopia_output!("connect_server_stopped.txt"),
            KopiaErrorClass::RepositoryUnavailable,
        ),
        (
            kopia_output!("connect_untrusted_ca.txt"),
            KopiaErrorClass::ServerCertificateUntrusted,
        ),
        (
            kopia_output!("connect_wrong_fingerprint.txt"),
            KopiaErrorClass::ServerCertificateUntrusted,
        ),
        (
            kopia_output!("connect_wrong_host_name.txt"),
            KopiaErrorClass::ServerCertificateUntrusted,
        ),
        (
            kopia_output!("connect_wrong_password.txt"),
            KopiaErrorClass::ServerAccessDenied,
        ),
        // What storage without a repository says, and what permits a create there.
        (
            "repository not initialized in the provided storage",
            KopiaErrorClass::NotFound,
        ),
    ] {
        // Failing at the login, and failing right after it.
        for command in ["repository connect", "repository status", "snapshot list"] {
            let kopia = FakeServer::new(&FakeServer::failing(command, stderr));
            let spec = bootstrap(json!({ "scanCatalog": true }));
            let err = flow(&kopia, &spec).await.expect_err("the bootstrap fails");
            assert_eq!(err.kopia_class(), class, "{command}: {err}");
            let argv = kopia.argv();
            assert!(argv.last().unwrap().starts_with(command), "{argv:#?}");
            assert_only_reads(&argv);

            let failure = result(&kopia, &spec)
                .await
                .failure
                .expect("a failure block");
            assert_eq!(failure.kopia_error_class, class.as_str());
            assert_eq!(failure.retry_recommended, class.is_retryable());
        }
    }
}

#[tokio::test]
async fn a_bootstrap_reports_the_server_as_the_repositorys_identity() {
    let listing = r#"[{"id":"k1","source":{"host":"ns","userName":"app","path":"/data"},"startTime":"2026-06-19T05:54:19Z","endTime":"2026-06-19T05:54:19Z"}]"#;
    let kopia = FakeServer::new(&format!(
        "  \"snapshot list\"*) echo '{listing}'; exit 0 ;;\n"
    ));
    let spec = bootstrap(json!({ "scanCatalog": true }));
    flow(&kopia, &spec).await.expect("the bootstrap succeeds");
    let argv = kopia.argv();
    assert_eq!(argv.len(), 3, "connect, status, list: {argv:#?}");
    assert!(argv[0].contains("--readonly"), "{argv:#?}");
    assert_only_reads(&argv);

    let result = result(&kopia, &spec).await;
    assert!(result.success && !result.created);
    let id = result.unique_id.expect("an identity");
    assert_eq!(id, "kopia-server:https://kopia:51515");
    assert!(matches!(
        ObservedRepositoryId::parse(&id),
        Some(ObservedRepositoryId::Server(_))
    ));
    assert_eq!(result.snapshot_count, Some(1));
    assert_eq!(result.snapshots.len(), 1);
    assert!(result.listed_ids.is_some());
    // These describe the storage, which nothing here can see.
    assert_eq!(
        (result.index_blob_count, result.epoch, result.blob_retention),
        (None, None, None)
    );
}

#[tokio::test]
async fn a_probe_skips_the_listing() {
    let kopia = FakeServer::new("");
    let spec = bootstrap(json!({ "scanCatalog": true, "probeOnly": true }));
    let result = result(&kopia, &spec).await;
    assert!(result.success);
    assert_eq!((result.snapshot_count, result.logical_bytes), (None, None));
    assert_eq!(kopia.argv().len(), 2, "connect and status");
}

/// The catalog scan has to know that the hostname is the login's.
#[tokio::test]
async fn login_mode_reaches_the_catalog_prefilter() {
    let entry = |id: &str, path: &str| {
        format!(
            r#"{{"id":"{id}","source":{{"host":"home","userName":"kopiur","path":"{path}"}},"startTime":"2026-06-19T05:54:19Z","endTime":"2026-06-19T05:54:19Z"}}"#
        )
    };
    let kopia = FakeServer::new(&format!(
        "  \"snapshot list\"*) echo '[{},{}]'; exit 0 ;;\n",
        entry("own", "/ns.east/app/data"),
        entry("foreign", "/ns.west/app/data"),
    ));
    let mut spec = bootstrap(json!({
        "scanCatalog": true, "catalogForeignPrefilterCluster": "east",
    }));
    let mut repository = server_repository();
    repository["kopiaServer"]["snapshotIdentity"] = json!("Login");
    spec.repository = serde_json::from_value(repository).unwrap();
    let result = result(&kopia, &spec).await;
    let ids: Vec<&str> = result.snapshots.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["own"]);
    assert_eq!(result.foreign_suffix_dropped, 1);
}

/// Admission refuses these settings. If one arrives anyway, the bootstrap must neither
/// apply it nor pretend it did.
#[tokio::test]
async fn a_setting_that_needs_the_storage_is_refused_before_kopia_runs() {
    let kopia = FakeServer::new("");
    let err = flow(&kopia, &bootstrap(json!({ "autoCreate": true })))
        .await
        .expect_err("refused");
    assert!(err.to_string().contains("`autoCreate`"), "{err}");
    assert_eq!(err.kopia_class(), KopiaErrorClass::UnsupportedOnServer);

    let mut throttled = bootstrap(json!({}));
    throttled.throttle.read_ops_per_second = Some(1);
    let err = flow(&kopia, &throttled).await.expect_err("refused");
    assert!(err.to_string().contains("`throttle`"), "{err}");
    assert_eq!(kopia.argv(), Vec::<String>::new());
}
