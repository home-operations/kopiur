use super::*;

use kopiur_kopia::testutil::{Shim, shim_in};
use kopiur_ops::browse::resolve::RepoHandle;
use serde_json::{Value, json};

const PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";

fn target(spec: Value, ca_bundle_pem: Option<&str>) -> BrowseTarget {
    let repo: kopiur_api::Repository = serde_json::from_value(json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Repository",
        "metadata": { "name": "nas", "namespace": "media" },
        "spec": spec,
    }))
    .unwrap();
    BrowseTarget {
        snapshot: "db-1".into(),
        namespace: "media".into(),
        session_namespace: "media".into(),
        kopia_snapshot_id: "kdead".into(),
        repo: RepoHandle::open((&repo).into()).unwrap(),
        ca_bundle_pem: ca_bundle_pem.map(str::to_string),
        projection: Default::default(),
    }
}

fn server(url: &str, trust: Value) -> Value {
    json!({ "backend": { "kopiaServer": {
        "url": url,
        "trust": trust,
        "login": { "username": "kopiur", "hostname": "home",
                   "passwordSecretRef": { "name": "kopia-login" } },
    } } })
}

/// A kopia that logs what it is run with: its arguments, its password, and the CA
/// file `SSL_CERT_FILE` names.
fn logging_kopia(then: &str) -> Shim {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let script = format!(
        "#!/bin/sh\n{{ echo \"$*\"; echo \"password=$KOPIA_PASSWORD\"; \
         if [ -n \"$SSL_CERT_FILE\" ]; then echo ca; cat \"$SSL_CERT_FILE\"; fi; }} >> {}\n{then}\n",
        log.display()
    );
    shim_in(dir, &script)
}

fn log_of(shim: &Shim) -> String {
    std::fs::read_to_string(shim.path().with_file_name("log")).unwrap()
}

async fn open(kopia: &Shim, target: &BrowseTarget) -> Result<Connection, CliError> {
    let env = BTreeMap::from([("KOPIA_PASSWORD".to_string(), "pw".to_string())]);
    let workdir = tempfile::tempdir().unwrap();
    let session = Connection::open(kopia.path(), target, &env, workdir.path()).await?;
    // A read while the working directory still exists, as in a real session.
    let mut out = Vec::new();
    session
        .stream(&SessionCmd::SnapshotListJson, &mut out)
        .await
        .expect("the read runs");
    Ok(session)
}

#[tokio::test]
async fn a_server_is_logged_in_to_read_only_with_the_pinned_certificate() {
    let kopia = logging_kopia("");
    let pin = json!({ "fingerprint": { "sha256": "AB".repeat(32) } });
    let target = target(server("https://kopia.example.com:51515", pin), None);
    let session = open(&kopia, &target).await.unwrap();
    assert!(matches!(session, Connection::Server(_)));
    let log = log_of(&kopia);
    let connect = log.lines().next().unwrap();
    for part in [
        "repository connect server --url https://kopia.example.com:51515",
        &format!("--server-cert-fingerprint {}", "ab".repeat(32)),
        "--override-username=kopiur",
        "--override-hostname=home",
        "--readonly",
    ] {
        assert!(connect.contains(part), "{part} is not in {connect}");
    }
    assert!(log.contains("password=pw"), "{log}");
}

#[tokio::test]
async fn every_local_command_gets_the_ca_bundle() {
    let kopia = logging_kopia("");
    let ca = json!({ "caBundle": { "name": "kopia-ca" } });
    let target = target(server("https://kopia.example.com:51515", ca), Some(PEM));
    open(&kopia, &target).await.unwrap();
    let log = log_of(&kopia);
    assert!(log.contains("snapshot list"), "{log}");
    // The connect and the read after it: kopia does not remember the file.
    assert_eq!(log.matches(PEM).count(), 2, "{log}");
}

#[tokio::test]
async fn direct_storage_is_opened_as_before() {
    let kopia = logging_kopia("");
    let spec = json!({
        "backend": { "s3": { "bucket": "b" } },
        "encryption": { "passwordSecretRef": { "name": "pw" } },
    });
    let session = open(&kopia, &target(spec, Some(PEM))).await.unwrap();
    assert!(matches!(session, Connection::Direct(_)));
    let log = log_of(&kopia);
    let connect = log.lines().next().unwrap();
    assert!(connect.starts_with("repository connect s3"), "{connect}");
    assert!(connect.contains("--readonly"), "{connect}");
    assert!(connect.contains("--root-ca-pem-base64"), "{connect}");
}

#[tokio::test]
async fn a_name_only_the_cluster_knows_is_explained() {
    let kopia = logging_kopia(
        "echo 'unable to open repository: error establishing session: Session(): rpc error: \
         code = Unavailable desc = connection error: desc = \"transport: Error while dialing: \
         dial tcp: lookup kopia.backups.svc: no such host\"' >&2; exit 1",
    );
    let url = "https://kopia.backups.svc:51515";
    let target = target(server(url, json!({ "systemRoots": {} })), None);
    let msg = open(&kopia, &target).await.err().unwrap().to_string();
    assert!(msg.contains(url), "{msg}");
    assert!(msg.contains("only exists inside the cluster"), "{msg}");
    assert!(msg.contains("drop --local"), "{msg}");
}

#[test]
fn only_service_names_are_called_cluster_names() {
    let name = |url: &str| cluster_name(&ServerUrl::parse(url).unwrap()).map(str::to_string);
    for inside in [
        "kopia",
        "kopia.backups.svc",
        "kopia.backups.svc.cluster.local",
    ] {
        let url = format!("https://{inside}:51515");
        assert_eq!(name(&url).as_deref(), Some(inside));
    }
    for outside in [
        "https://kopia.example.com",
        "https://kopia.backups",
        "https://svc.example.com",
        "https://192.0.2.7:51515",
        "https://[2001:db8::7]:51515",
        "https://localhost:51515",
    ] {
        assert_eq!(name(outside), None, "{outside}");
    }
}

#[test]
fn each_failure_gets_the_advice_that_fits_it() {
    let access = |trust: Value| {
        let target = target(server("https://kopia.example.com", trust), Some(PEM));
        match target.repo.route {
            RepositoryRoute::Server(server) => server,
            RepositoryRoute::Direct(_) => unreachable!("a server spec"),
        }
    };
    let ca = access(json!({ "caBundle": { "name": "kopia-ca" } }));
    let roots = access(json!({ "systemRoots": {} }));
    let untrusted = KopiaErrorClass::ServerCertificateUntrusted;
    assert!(advice(&ca, untrusted, true).contains("keychain"));
    assert!(!advice(&ca, untrusted, false).contains("keychain"));
    assert!(advice(&roots, untrusted, true).contains("trust"));
    let denied = advice(&roots, KopiaErrorClass::ServerAccessDenied, false);
    assert!(denied.contains("kopiur@home"), "{denied}");
    let down = advice(&roots, KopiaErrorClass::RepositoryUnavailable, false);
    assert!(down.contains("reachable from this machine"), "{down}");
    // Every message ends in something to do.
    for class in KopiaErrorClass::ALL {
        assert!(advice(&roots, class, false).contains("Fix: "), "{class:?}");
    }
}
