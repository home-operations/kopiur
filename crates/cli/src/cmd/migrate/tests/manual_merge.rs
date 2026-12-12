//! #871 I4 end to end through `run()`: VolSync's scheduled + manual
//! ReplicationSources on one PVC become one policy (with the trigger) and one
//! schedule — one file, no second policy.

use super::*;

const PAIR: &str = "\
apiVersion: volsync.backube/v1alpha1
kind: ReplicationSource
metadata: { name: app, namespace: media }
spec:
  sourcePVC: app-data
  trigger: { schedule: \"0 * * * *\" }
  kopia: { repository: vs-kopia }
---
apiVersion: volsync.backube/v1alpha1
kind: ReplicationSource
metadata: { name: app-manual, namespace: media }
spec:
  sourcePVC: app-data
  trigger: { manual: \"v1.2.3\" }
  kopia: { repository: vs-kopia }
";

#[tokio::test]
async fn scheduled_and_manual_pair_emit_one_policy_and_one_schedule() {
    let dir = scratch("manual-merge");
    let src = write(&dir, "src.yaml", PAIR);
    let out_dir = dir.join("out");
    let (global, args) = parse(&[
        "kubectl-kopiur",
        "migrate",
        "volsync",
        "-f",
        &src,
        "--repository",
        "nas",
        "--out-dir",
        out_dir.to_str().unwrap(),
    ]);
    run(&global, &args).await.unwrap();
    let app = std::fs::read_to_string(out_dir.join("app.yaml")).unwrap();
    assert_eq!(app.matches("kind: SnapshotPolicy").count(), 1, "{app}");
    assert_eq!(app.matches("kind: SnapshotSchedule").count(), 1, "{app}");
    assert!(app.contains("manual: v1.2.3"), "{app}");
    assert!(
        !out_dir.join("app-manual.yaml").exists(),
        "the manual source is merged, not emitted as a second policy"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
