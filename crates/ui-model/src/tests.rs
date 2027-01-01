use super::*;

/// A scratch directory that removes itself when the test ends.
struct TempDir(std::path::PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn exports_every_wire_type_as_typescript() {
    let dir = TempDir(std::env::temp_dir().join(format!("kopiur-ui-model-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);

    export_all(&dir.0).expect("export_all should write TypeScript definitions");

    for file in ["Problem.ts", "RepositoryGraph.ts", "SnapshotPhaseView.ts"] {
        assert!(
            dir.0.join(file).is_file(),
            "expected {file} in {}",
            dir.0.display()
        );
    }

    let phase = std::fs::read_to_string(dir.0.join("SnapshotPhaseView.ts")).unwrap();
    assert!(
        phase.contains("\"unknown\""),
        "SnapshotPhaseView must expose the camelCase `unknown` fallback variant, got:\n{phase}"
    );

    let source = std::fs::read_to_string(dir.0.join("RestoreSourceBody.ts")).unwrap();
    assert!(
        source.contains("snapshotRef"),
        "RestoreSourceBody must be externally tagged with camelCase variants, got:\n{source}"
    );

    // 64-bit counters must land as `number`: they arrive through
    // `JSON.parse`, which never produces a `bigint`.
    let repo = std::fs::read_to_string(dir.0.join("RepositorySummary.ts")).unwrap();
    assert!(
        repo.contains("snapshotCount?: number | null"),
        "i64 fields must be exported as `number`, got:\n{repo}"
    );
    assert!(
        !repo.contains("bigint"),
        "no wire field may be typed `bigint`, got:\n{repo}"
    );

    // Request bodies carry `#[ts(optional_fields = nullable)]`, so a
    // `#[serde(default)]` option is omittable in TypeScript too.
    let session = std::fs::read_to_string(dir.0.join("SessionCreateBody.ts")).unwrap();
    assert!(
        session.contains("ttlSeconds?:"),
        "request-body options must export as optional keys, got:\n{session}"
    );

    // Exactly one file per wire type. This is the assertion that fails when a
    // root is dropped from `export_all` (or a type stops being reachable from
    // one), which the per-file checks above cannot catch.
    let exported = std::fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".ts"))
        .count();
    assert_eq!(
        exported, 93,
        "expected one .ts file per wire type; add the new type's root to \
             `export_all` and bump this count deliberately. 64 -> 65 when \
             `GateSeverityView` replaced `GateHit.severity`/`GateDescriptor.severity`'s \
             `String`, so one gate registry can no longer be described by two \
             vocabularies; 65 -> 66 when `ReplicationsView` moved here from \
             `kopiur-ui/src/api/replications.rs`, where it was a wire shape the \
             SPA would have had to hand-write; 66 -> 69 for `RestoreDetail` and \
             its two new sub-objects (`RestoreSourceView`, `RestoreTargetView`), \
             so the restore detail route stops answering with the list's row; \
             69 -> 72 for `RetentionPlan` and its `RetentionBucket` / \
             `RetentionCandidate`, so the retention screen can show the whole \
             bucket instead of one snapshot's verdict; 72 -> 73 for \
             `DoctorScopeView`, which puts each doctor check's real scope on \
             the wire — the client had been reconstructing it from a \
             hand-maintained table, and the table said `repositories-ready` \
             was namespace-scoped when `list_repos` lists `ClusterRepository` \
             cluster-wide; 73 -> 74 for `CatalogCoverageView` (#476), so the \
             discovered-backup count says when it is only the newest window; \
             74 -> 75 for `AdmittedNamespacesView`, which names a \
             `ClusterRepository`'s admission from its spec instead of passing \
             the controller's `-1` (all) / `0` (selector) sentinels through as \
             a count; 75 -> 76 for `NamespaceSummary`, the namespace \
             switcher's list; 76 -> 80 for `OverviewView` and its \
             `KindTally`, `HealthCount` and `ObjectKind`, the overview's \
             fleet-by-kind tiles; 80 -> 82 for `ReplicationRef` and its \
             `ReplicationKind`, so a repository's replications carry their \
             kind and namespace and the SPA never joins on a bare name; \
             82 -> 83 for `DoctorObjectView`, so a doctor check names each \
             object it found instead of only one sentence about them all; \
             83 -> 85 for `DoctorOutcomeView` and `DoctorDenialView` (#798), so \
             a check the user may not run is an outcome with typed denials \
             instead of a `Warn` whose message the SPA searched for a marker; \
             85 -> 86 for `RestoreRetryView` (#813), so a restore waiting to run \
             again after a repository outage says when, as a time and not prose; \
             86 -> 90 for `ReadinessModeView`, `RunVerdictView`, \
             `TriggerPhaseView` and `TriggerView` (#871), so the policy, \
             schedule and maintenance rows say whether `Ready` waits on run \
             outcomes, how the last run went, and where a GitOps manual \
             trigger stands; 90 -> 91 for `NodePresence`, so a repository this \
             view did not list is not drawn as one that does not exist; 91 -> 92 for \
             `DoctorOtherObjectView`, so a doctor finding on a kind this build \
             does not know reaches the console instead of living only in the \
             check's one sentence; 92 -> 93 for `RepositoryAccessView`, which \
             replaced a `serverBacked` flag that could not tell hosting a web UI \
             from being behind somebody else's kopia server"
    );
}
