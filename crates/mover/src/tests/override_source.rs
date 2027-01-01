//! The snapshot arm records under `--override-source=<ResolvedIdentity::source_spec()>`
//! (WI-58 / MOV-11): the recorded identity and the verify/list scoping string
//! are the same function, so they can never fork.

use super::*;

#[cfg(unix)]
#[tokio::test]
async fn override_source_equals_source_spec() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    // Every argv is logged on its own line; policy writes succeed, the create
    // fails after logging (the argv is all this test inspects).
    let s = shim(&format!(
        r#"#!/bin/sh
for a in "$@"; do echo "$a" >> "{log}"; done
echo "--" >> "{log}"
case "$*" in
  "policy "*) exit 0 ;;
  *) echo "stop after argv capture" 1>&2; exit 1 ;;
esac
"#,
        log = log.display(),
    ));
    let spec: MoverWorkSpec = serde_json::from_value(serde_json::json!({
        "version": 1,
        "operation": { "snapshot": { "sourcePath": "/data" } },
        "identity": { "username": "mydb", "hostname": "prod", "sourcePath": "/pvc/mydb" },
        "repository": { "filesystem": { "path": "/repo" } },
        "targetRef": {
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Snapshot",
            "name": "mydb-1",
            "namespace": "prod",
        },
    }))
    .expect("snapshot work spec decodes");
    let reporter = StatusReporter::log_only(spec.target_ref.clone());

    let _ = run_operation(&s.session(), &spec, &reporter, None).await;

    let argv = std::fs::read_to_string(&log).unwrap();
    let words: Vec<&str> = argv.lines().collect();
    let create = words
        .split(|w| *w == "--")
        .find(|inv| inv.starts_with(&["snapshot", "create"]))
        .unwrap_or_else(|| panic!("no `snapshot create` invocation in:\n{argv}"));
    let pos = create
        .iter()
        .position(|w| *w == "--override-source")
        .unwrap_or_else(|| panic!("no --override-source in {create:?}"));
    assert_eq!(create[pos + 1], spec.identity.source_spec());
    assert_eq!(create[pos + 1], "mydb@prod:/pvc/mydb");
}
