//! Bootstrapping a repository that lives behind a server.

use serde_json::json;

use crate::server::{LOGIN, PER_POLICY, Server, Trust, password, work_spec};

const NOBODY: (&str, &str, &str) = ("kopiur-bootstrap", "ns", "");

#[test]
fn a_bootstrap_adopts_the_server_and_lists_what_the_login_sees() {
    let server = Server::start(&PER_POLICY);
    let id = server.snapshot_of_someone_else();
    let before = server.snapshots();
    for trust in [Trust::Fingerprint, Trust::CaBundle] {
        server.mover_ok(&work_spec(
            json!({ "bootstrapRepository": { "scanCatalog": true } }),
            server.repository(trust, "PerPolicy"),
            NOBODY,
        ));
        let result = server.kube.result();
        assert_eq!(result["success"], true, "{result:#}");
        assert_eq!(result["created"], false);
        assert_eq!(result["uniqueId"], format!("kopia-server:{}", server.url()),);
        assert_eq!(result["snapshotCount"], 1);
        assert_eq!(result["snapshots"][0]["id"], id);
    }
    assert_eq!(server.snapshots(), before);
}

/// Each needs different advice, and none may be read as "no repository here yet".
#[test]
fn a_failed_bootstrap_reports_why() {
    let mut server = Server::start(&[]);
    let spec = |trust| {
        work_spec(
            json!({ "bootstrapRepository": { "scanCatalog": true } }),
            server.repository(trust, "PerPolicy"),
            NOBODY,
        )
    };
    let (pinned, untrusted) = (spec(Trust::Fingerprint), spec(Trust::SystemRoots));
    let class = |server: &Server| {
        let result = server.kube.result();
        assert_eq!(result["success"], false, "{result:#}");
        assert_eq!(result.get("uniqueId"), None, "{result:#}");
        result["failure"]["kopiaErrorClass"].clone()
    };

    let out = server.mover_with_password(&pinned, "wrong");
    assert!(!out.status.success());
    assert_eq!(class(&server), "ServerAccessDenied");

    server.mover_fails(&untrusted);
    assert_eq!(class(&server), "ServerCertificateUntrusted");

    server.stop();
    let out = server.mover_with_password(&pinned, &password(LOGIN));
    assert!(!out.status.success());
    assert_eq!(class(&server), "RepositoryUnavailable");
}
