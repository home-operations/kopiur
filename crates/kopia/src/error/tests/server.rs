//! Classification of a repository server's errors, over kopia's captured output. The
//! fixtures are compared with the live binary by `tests/integration_server`.

use super::*;

macro_rules! fixture {
    ($name:literal) => {
        (
            $name,
            include_str!(concat!("../../../tests/fixtures/server/", $name)),
        )
    };
}

/// What a Kopiur login can run into, and the class each has to get.
const FIXTURES: &[((&str, &str), KopiaErrorClass)] = &[
    (
        fixture!("connect_wrong_password.txt"),
        KopiaErrorClass::ServerAccessDenied,
    ),
    (
        fixture!("connect_unregistered_user.txt"),
        KopiaErrorClass::ServerAccessDenied,
    ),
    (
        fixture!("open_wrong_password.txt"),
        KopiaErrorClass::ServerAccessDenied,
    ),
    (
        fixture!("snapshot_create_denied.txt"),
        KopiaErrorClass::ServerAccessDenied,
    ),
    (
        fixture!("snapshot_create_policy_denied.txt"),
        KopiaErrorClass::ServerAccessDenied,
    ),
    (
        fixture!("policy_set_denied.txt"),
        KopiaErrorClass::ServerAccessDenied,
    ),
    (
        fixture!("policy_set_global_denied.txt"),
        KopiaErrorClass::ServerAccessDenied,
    ),
    (
        fixture!("snapshot_delete_hidden.txt"),
        KopiaErrorClass::ServerAccessDenied,
    ),
    (
        fixture!("connect_wrong_fingerprint.txt"),
        KopiaErrorClass::ServerCertificateUntrusted,
    ),
    (
        fixture!("open_changed_certificate.txt"),
        KopiaErrorClass::ServerCertificateUntrusted,
    ),
    (
        fixture!("connect_untrusted_ca.txt"),
        KopiaErrorClass::ServerCertificateUntrusted,
    ),
    (
        fixture!("open_untrusted_ca.txt"),
        KopiaErrorClass::ServerCertificateUntrusted,
    ),
    (
        fixture!("connect_wrong_host_name.txt"),
        KopiaErrorClass::ServerCertificateUntrusted,
    ),
    (
        fixture!("direct_only.txt"),
        KopiaErrorClass::UnsupportedOnServer,
    ),
    (
        fixture!("sync_to_direct_only.txt"),
        KopiaErrorClass::UnsupportedOnServer,
    ),
    // An outage stays an outage: retryable, and not a refusal.
    (
        fixture!("connect_server_stopped.txt"),
        KopiaErrorClass::RepositoryUnavailable,
    ),
    (
        fixture!("open_server_stopped.txt"),
        KopiaErrorClass::RepositoryUnavailable,
    ),
    // Never valid, so not worth a retry.
    (fixture!("connect_http_url.txt"), KopiaErrorClass::Unknown),
    // "Gone" must stay apart from "not allowed": only the first releases a finalizer.
    (
        fixture!("snapshot_delete_missing.txt"),
        KopiaErrorClass::Unknown,
    ),
    (
        fixture!("snapshot_restore_hidden.txt"),
        KopiaErrorClass::NotFound,
    ),
];

#[test]
fn server_output_is_classified_by_what_has_to_be_fixed() {
    let wrong: Vec<_> = FIXTURES
        .iter()
        .map(|((name, text), want)| (*name, KopiaErrorClass::classify_from_server(text), *want))
        .filter(|(_, got, want)| got != want)
        .collect();
    assert!(wrong.is_empty(), "(fixture, got, want): {wrong:#?}");
}

/// Every text `classify` looks for, read from its source so that a new one is covered.
fn classify_needles() -> Vec<&'static str> {
    let needles: Vec<_> = include_str!("../class.rs")
        .split("s.contains(\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect();
    for known in ["lock", "forbidden", "x509"] {
        assert!(needles.contains(&known), "{known} not in {needles:?}");
    }
    needles
}

/// kopia repeats the server's address and the login. A server called
/// `kopia.block-storage.svc` that is down is down, not locked.
#[test]
fn the_servers_address_and_the_login_never_choose_the_class() {
    let mut wrong = Vec::new();
    for needle in classify_needles() {
        let host = format!("kopia.x{needle}x.svc");
        let login = format!("x{needle}x@x{needle}x");
        for ((name, text), want) in FIXTURES {
            let text = text
                .replace("127.0.0.1", &host)
                .replace("alice@home", &login)
                .replace("nobody@home", &login)
                .replace("app@ns", &login);
            let got = KopiaErrorClass::classify_from_server(&text);
            if got != *want {
                wrong.push(format!("{needle:?} in {name}: {got}, want {want}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
}

/// Texts that are not in a fixture, with a name in them that reads like an error.
#[test]
fn names_in_other_server_output_never_choose_the_class() {
    for (text, want) in [
        (
            "Snapshotting app@ns:/data ...\n\
             error uploading: unable to read \"access denied.txt\": input/output error",
            KopiaErrorClass::Unknown,
        ),
        (
            "error uploading: open /data/access denied for all.txt: no such file or directory",
            KopiaErrorClass::NotFound,
        ),
        (
            "can't save policy for clock@home:/data: error writing policy manifest: \
             rpc error: code = Unknown desc = PutBlob: Access Denied.",
            KopiaErrorClass::AccessDenied,
        ),
        (
            "Restoring to local filesystem (/my lock/forbidden) with parallelism=8...\n\
             unable to open snapshot file for /restore/clock: object not found",
            KopiaErrorClass::NotFound,
        ),
        // The connection is lost after the session was set up.
        (
            "error uploading /data/forbidden: rpc error: code = Unavailable desc = error \
             reading from server: EOF",
            KopiaErrorClass::RepositoryUnavailable,
        ),
        // A name with one quote. Which quotes belong together is then unknown, so none
        // is removed: the cause must not go with them.
        (
            "error uploading: open /data/5\" disk.img: permission denied",
            KopiaErrorClass::PermissionDenied,
        ),
        (
            "unable to read /data/5\" disk.img in \"backup\": no such file or directory",
            KopiaErrorClass::NotFound,
        ),
    ] {
        assert_eq!(KopiaErrorClass::classify_from_server(text), want, "{text}");
    }
}

/// `classify` serves direct connections, where these texts come from a storage backend.
/// The new classes must never reach it: an S3 endpoint with a bad certificate is an
/// outage that is retried, and a denied bucket has its own advice.
#[test]
fn a_direct_connection_never_gets_a_server_class() {
    for ((name, text), _) in FIXTURES {
        let class = KopiaErrorClass::classify(text);
        assert!(
            !matches!(
                class,
                KopiaErrorClass::ServerAccessDenied
                    | KopiaErrorClass::ServerCertificateUntrusted
                    | KopiaErrorClass::UnsupportedOnServer
            ),
            "{name}: {class}"
        );
    }
}

/// The server passes errors of its own storage through. They are not about this login or
/// this server's certificate, so they keep the storage backend's classes.
#[test]
fn errors_of_the_servers_own_storage_keep_their_class() {
    for (text, want) in [
        (
            "error writing content: rpc error: code = Unknown desc = PutBlob: Access Denied.",
            KopiaErrorClass::AccessDenied,
        ),
        (
            "rpc error: code = Unknown desc = Get \"https://s3.example.com\": tls: failed to \
             verify certificate: x509: certificate has expired",
            KopiaErrorClass::RepositoryUnavailable,
        ),
    ] {
        assert_eq!(KopiaErrorClass::classify_from_server(text), want, "{text}");
    }
}

fn denied(stderr: &str) -> KopiaError {
    KopiaError::NonZeroExit {
        args: "snapshot create /data".into(),
        code: Some(1),
        class: KopiaErrorClass::classify_from_server(stderr),
        stderr_tail: tail_lines(stderr),
    }
}

/// A refused login and a missing access rule are fixed in different places.
#[test]
fn a_denial_tells_the_login_from_the_access_rules() {
    let commands = ["kopia server acl add --user=a@b".to_string()];
    for (name, text) in [
        fixture!("connect_wrong_password.txt"),
        fixture!("connect_unregistered_user.txt"),
        fixture!("open_wrong_password.txt"),
    ] {
        let denial = denied(text).server_denial();
        assert_eq!(denial, Some(ServerDenial::Login), "{name}");
        let message = ServerDenial::Login.message(&commands);
        assert!(message.contains("password Secret"), "{message}");
        assert!(!message.contains("acl add"), "{message}");
    }
    for (name, text) in [
        fixture!("snapshot_create_denied.txt"),
        fixture!("snapshot_create_policy_denied.txt"),
        fixture!("policy_set_denied.txt"),
        fixture!("snapshot_delete_hidden.txt"),
    ] {
        let denial = denied(text).server_denial();
        assert_eq!(denial, Some(ServerDenial::AccessRule), "{name}");
    }
    let (_, stopped) = fixture!("open_server_stopped.txt");
    assert_eq!(denied(stopped).server_denial(), None);
}

/// Only a later caller knows the refused identity. Without it the message still says
/// what to do, and with it the commands are ready to paste.
#[test]
fn an_access_rule_denial_carries_the_callers_commands() {
    let generic = ServerDenial::AccessRule.message(&[]);
    assert!(generic.contains("both snapshots and policies"), "{generic}");

    let commands = ["acl one".to_string(), "acl two".to_string()];
    assert_eq!(
        ServerDenial::AccessRule.message(&commands),
        "the kopia server denied access: no access rule allows this login to do this. \
         Fix: on the server, run `acl one` and `acl two`, then refresh or restart the server"
    );
}
