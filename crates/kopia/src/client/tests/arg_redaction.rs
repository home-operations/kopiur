//! A secret argument reaches kopia and nothing else: not `Debug`, not an error, not the
//! log.

use super::*;
use crate::testutil::shim;

const SECRET: &str = "hunter2";

fn argv() -> Vec<Arg> {
    vec![
        Arg::Plain("server".into()),
        Arg::Plain("--server-password".into()),
        Arg::Secret(SECRET.into()),
    ]
}

#[test]
fn a_secret_prints_as_stars() {
    assert_eq!(display_args(&argv()), "server --server-password ***");
    let debug = format!("{:?}", argv());
    assert_eq!(debug, r#"["server", "--server-password", "***"]"#);
}

/// The process gets the real value; both the argv and kopia's own echo of it are
/// redacted in the error.
#[tokio::test]
async fn a_failed_run_does_not_reveal_a_secret() {
    // Fails with 9 if the secret did not arrive.
    let s = shim(&format!(
        r#"#!/bin/sh
[ "$3" = "{SECRET}" ] || exit 9
echo "kopia: error: unexpected '$3', try --help" 1>&2
exit 1
"#
    ));
    let err = s
        .client()
        .runner
        .run_ok_full(&argv(), &BTreeMap::new())
        .await
        .err()
        .expect("the shim exits 1");
    assert!(
        matches!(err, KopiaError::NonZeroExit { code: Some(1), .. }),
        "{err:?}"
    );
    for shown in [err.to_string(), format!("{err:?}")] {
        assert!(!shown.contains(SECRET), "{shown}");
    }
    assert_eq!(
        err.stderr_tail(),
        Some("kopia: error: unexpected '***', try --help")
    );
}

#[tokio::test]
async fn a_timed_out_run_does_not_reveal_a_secret() {
    let s = shim("#!/bin/sh\nexec sleep 300\n");
    let client = KopiaClient::builder()
        .binary(s.path())
        .default_timeout(Duration::from_millis(50))
        .build();
    let err = client
        .runner
        .run_ok_full(&argv(), &BTreeMap::new())
        .await
        .err()
        .expect("the shim hangs");
    assert_eq!(
        err.to_string(),
        "kopia `server --server-password ***` timed out after 0s"
    );
}

/// The lines logged at `target: "kopia"` are the ones this returns.
#[tokio::test]
async fn stderr_is_redacted_line_by_line_and_an_empty_secret_changes_nothing() {
    let text = "a hunter2\nb\nhunter2hunter2";
    let got = drain_stderr_logged(text.as_bytes(), Redactor::for_args(&argv()))
        .await
        .unwrap();
    assert_eq!(got, "a ***\nb\n******");

    let empty = Redactor::for_args(&[Arg::Secret(String::new())]);
    let got = drain_stderr_logged(text.as_bytes(), empty).await.unwrap();
    assert_eq!(got, text);
}
