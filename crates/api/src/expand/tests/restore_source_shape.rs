use super::*;

/// A behavioral witness that the two classifiers AGREE on every wire form.
///
/// It is NOT what makes a fifth form impossible to land silently — this test's inputs
/// are a hardcoded list of four literals, so a fifth `snapshot_policy::SourceShape`
/// variant would simply be absent from `cases` and never checked. The earlier version
/// of this doc claimed otherwise, which is exactly the kind of overclaim that lets the
/// gap it describes reopen.
///
/// **The real obligation lives in the code**: `expand::source_shape` is a `match` over
/// `snapshot_policy::source_shape(source)`, so a fifth variant there makes that `match`
/// non-exhaustive and the crate stops compiling until someone decides what the new form
/// means for a restore. Before that coupling, a fifth `Source` FIELD folded into
/// `SourceShape::Invalid` and `restore_source_path` answered for it by accident — which
/// is exactly what a `stream` source did before it got its own arm.
///
/// What this test still earns its keep for: the two classifiers could agree
/// STRUCTURALLY and still disagree on WHICH arm a form maps to (a copy-paste in the
/// coupled `match` sending `nfs` to `Stream`, say). Nothing in the type system catches
/// that; this does.
#[test]
fn source_shape_classifies_every_wire_form() {
    let cases: Vec<(&str, Source)> = vec![
        ("pvc", pvc_source("data")),
        (
            "pvcSelector",
            selector_source(Some(SourcePathStrategy::PvcName), vec![]),
        ),
        ("nfs", nfs_source("/export/data")),
        ("stream", stream_source("postgres.sql")),
    ];
    for (kind, source) in &cases {
        // The wire-form resolver agrees this is a real, singular form...
        let wire = crate::snapshot_policy::source_shape(source)
            .unwrap_or_else(|e| panic!("{kind} is a valid source form: {e}"));
        assert_eq!(wire.kind_str(), *kind);

        // ...and the restore classifier gives it a NAMED arm, never `Invalid`.
        let shape = source_shape(source);
        let named = match shape {
            SourceShape::Pvc { .. } => "pvc",
            SourceShape::Selector { .. } => "pvcSelector",
            SourceShape::Nfs => "nfs",
            SourceShape::Stream => "stream",
            SourceShape::Invalid => panic!(
                "`{kind}` is a valid source form but the restore classifier calls it malformed; \
                 give it its own `SourceShape` arm and decide what it means for a restore"
            ),
        };
        assert_eq!(named, *kind, "the two classifiers must agree on the form");
    }

    // `Invalid` is reserved for a genuinely malformed stored object: nothing set…
    assert_eq!(source_shape(&Source::default()), SourceShape::Invalid);
    assert!(crate::snapshot_policy::source_shape(&Source::default()).is_err());

    // …or SEVERAL set. The pre-coupling classifier picked a winner by field order
    // (`pvcSelector` first, then `pvc`), so a multi-set source resolved a path as
    // though it were well-formed. Both classifiers now call it malformed.
    let mut multi = pvc_source("data");
    multi.nfs = Some(crate::NfsVolume {
        server: "nfs.example".into(),
        path: "/export/data".into(),
    });
    assert_eq!(source_shape(&multi), SourceShape::Invalid);
    assert!(crate::snapshot_policy::source_shape(&multi).is_err());

    let mut selector_and_pvc = selector_source(Some(SourcePathStrategy::PvcName), vec![]);
    selector_and_pvc.pvc = Some(crate::snapshot_policy::PvcSource {
        name: "data".into(),
    });
    assert_eq!(source_shape(&selector_and_pvc), SourceShape::Invalid);
}

/// A MALFORMED governing source can no longer resolve a restore path by accident —
/// the #451 bug reached through the classifier instead of through a `stream` source.
///
/// Both halves used to answer, wrongly and silently:
/// * nothing set ⇒ rule (3) handed `effective_source` an all-`None` source, whose
///   `kopia_source_path` is `None` — the PATHLESS identity `user@host:`, which kopia
///   reads as a relative filesystem path and matches against every member of the
///   repository.
/// * `pvc` beside `pvcSelector` ⇒ the old field-order precedence called it a selector
///   and derived a per-target path; with the fields the other way round it returned
///   `sources[0]`'s own `/pvc/<name>` — a REAL path holding another volume's data,
///   under a green `Completed`.
#[test]
fn a_malformed_governing_source_fails_the_restore_path_closed() {
    let malformed = |p: &SnapshotPolicy| {
        let err = restore_source_path(p, None, &target("billing", "pgdata")).unwrap_err();
        assert!(
            matches!(&err, ValidationError::InvalidFieldValue { field, reason }
                if field == "spec.source.fromPolicy.sourcePath"
                    && reason.contains("exactly one of")),
            "got {err:?}"
        );
    };

    // Nothing set.
    malformed(&policy_with(vec![Source::default()]));

    // Several set.
    let mut multi = pvc_source("data");
    multi.nfs = Some(crate::NfsVolume {
        server: "nfs.example".into(),
        path: "/export/data".into(),
    });
    malformed(&policy_with(vec![multi]));

    // An explicit override still wins outright: rule (1) runs before any
    // classification, so a user who names the path is never blocked by a policy
    // they may not be able to edit.
    let p = policy_with(vec![Source::default()]);
    assert_eq!(
        restore_source_path(&p, Some("/pvc/pgdata"), &target("billing", "pgdata")).unwrap(),
        RestoreSourcePath::Override("/pvc/pgdata".into())
    );

    // A zero-source legacy policy is NOT a malformed governing source: it has no
    // source at all, and keeps its documented tolerance.
    assert_eq!(
        restore_source_path(&policy_with(vec![]), None, &target("billing", "pgdata")).unwrap(),
        RestoreSourcePath::PolicySource(None)
    );
}

/// A `stream` source contributes nothing to a PVC restore's path derivation, and
/// says so through its own arm rather than by being mistaken for malformed.
///
/// Behaviorally this is byte-identical to the pre-`Stream`-arm answer — which is
/// the point: the variant is a clarity and exhaustiveness fix, not a semantic one,
/// and this test is what proves the refactor changed no answer. A stream policy's
/// only derivable path comes from rule (3) (`sources[0]`'s own path), which for a
/// stream source is `/stream/<fileName>`.
#[test]
fn a_stream_source_is_never_addressed_by_a_pvc_target() {
    // Rule (2) cannot match a stream source: there is no PVC name to compare.
    let p = policy_with(vec![stream_source("postgres.sql")]);
    assert_eq!(
        restore_source_path(&p, None, &target("billing", "postgres.sql")).unwrap(),
        RestoreSourcePath::PolicySource(Some("/stream/postgres.sql".into())),
        "a stream policy falls through to its own source path, not to a /pvc/ guess"
    );

    // Mixed with a plain `pvc:` source, the exact PVC match still wins and the
    // stream source is simply skipped.
    let mixed = policy_with(vec![stream_source("postgres.sql"), pvc_source("data")]);
    assert_eq!(
        restore_source_path(&mixed, None, &target("billing", "data")).unwrap(),
        RestoreSourcePath::PolicySource(Some("/pvc/data".into()))
    );

    // Alongside a selector, a stream source neither supplies nor blocks the
    // agreed derivation (rule 4) — it is skipped like an `nfs` source.
    let with_selector = policy_with(vec![
        stream_source("postgres.sql"),
        selector_source(Some(SourcePathStrategy::PvcName), vec![]),
    ]);
    assert_eq!(
        restore_source_path(&with_selector, None, &target("billing", "pgdata")).unwrap(),
        RestoreSourcePath::DerivedFromTarget("/pvc/pgdata".into())
    );
}
