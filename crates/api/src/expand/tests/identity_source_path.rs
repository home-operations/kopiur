use super::*;

/// A hand-written PVC pin against a `stream` (or `nfs`) source is REFUSED, so an
/// `EffectiveSource` can never carry both a `pvc` target and a `stream` producer.
///
/// That combination had two different kopia paths and its two consumers picked
/// different ones: `kopia_source_path` checks `pvc` first, so `identity_source_path`
/// — hence the mover's `--override-source`, hence the RECORDED manifest — answered
/// `/pvc/<name>`, while `snapshot::build`'s stream arm derives `/stream/<fileName>`
/// for the work spec. Verification and every `fromPolicy` restore look under the
/// stream path and find nothing, so the policy's quick verify fails TERMINALLY on a
/// policy whose snapshots are real.
///
/// Nothing upstream rejects the input (`validate::snapshot` does not look at
/// `Snapshot.spec.source`; the webhook's pin refusals cover other shapes), which is
/// why the refusal lives in the derivation itself.
#[test]
fn a_pvc_pin_is_refused_against_a_source_that_has_no_pvc() {
    let pin = |index: u32| SnapshotSourceRef {
        source_index: index,
        target: SnapshotSourceTarget::Pvc(target("billing", "data")),
        group: None,
    };

    for (kind, source) in [
        ("stream", stream_source("postgres.sql")),
        ("nfs", nfs_source("/export/data")),
    ] {
        let policy = policy_with(vec![source]);
        let err = effective_source(&policy, Some(&pin(0)))
            .expect_err("a PVC pin onto a non-PVC source is refused");
        assert!(
            matches!(&err, ValidationError::InvalidFieldValue { field, reason }
                if field == "spec.source.target.pvc"
                    && reason.contains(kind)
                    && reason.contains("billing/data")),
            "{kind}: got {err:?}"
        );
    }

    // Both PVC-shaped forms still accept a pin, unchanged: the selector fan-out
    // member (the ordinary case) and a plain `pvc:` source pinned explicitly.
    let selector = policy_with(vec![selector_source(
        Some(SourcePathStrategy::PvcName),
        vec![],
    )]);
    let eff = effective_source(&selector, Some(&pin(0))).expect("a fan-out member resolves");
    assert_eq!(
        eff.kopia_source_path(SourcePathStrategy::PvcName)
            .as_deref(),
        Some("/pvc/data")
    );
    assert!(
        eff.stream.is_none(),
        "a PVC-pinned run carries no stream producer"
    );

    let plain = policy_with(vec![pvc_source("other")]);
    let eff = effective_source(&plain, Some(&pin(0))).expect("a pinned plain pvc source resolves");
    assert_eq!(
        eff.kopia_source_path(SourcePathStrategy::PvcName)
            .as_deref(),
        Some("/pvc/data")
    );

    // And the UNPINNED stream path is untouched — the refusal is pin-only.
    let stream_policy = policy_with(vec![stream_source("postgres.sql")]);
    let eff = effective_source(&stream_policy, None).expect("an unpinned stream source resolves");
    assert!(eff.pvc.is_none());
    assert_eq!(
        eff.kopia_source_path(SourcePathStrategy::PvcName)
            .as_deref(),
        Some("/stream/postgres.sql")
    );
}

/// The load-bearing assertion: the ONE derivation every identity site now calls
/// yields the stream root, and specifically NOT `/data`, NOT `/pvc/...`, and NOT
/// the pathless form. A sixth site cannot drift because [`IdentityInputs`] no
/// longer accepts the raw `pvc`/`nfs` pieces to re-derive from — it takes only
/// this function's answer.
#[test]
fn identity_source_path_of_a_stream_policy_is_the_stream_root() {
    let policy = policy_with(vec![stream_source("postgres.sql")]);
    let path = identity_source_path(&policy, None).expect("a stream policy derives a path");
    assert_eq!(path.as_deref(), Some("/stream/postgres.sql"));
    // The three wrong answers the five sites used to give.
    assert_ne!(path.as_deref(), Some("/data"));
    assert_ne!(path.as_deref(), Some("/pvc/app"));
    assert!(path.is_some(), "a pathless identity matches every source");
}

/// `sourcePathOverride` still wins over the stream root, exactly as it does for a
/// PVC or NFS source.
#[test]
fn identity_source_path_honours_an_override_on_a_stream_source() {
    let mut source = stream_source("postgres.sql");
    source.source_path_override = Some("/custom/dump".to_string());
    let policy = policy_with(vec![source]);
    assert_eq!(
        identity_source_path(&policy, None).unwrap().as_deref(),
        Some("/custom/dump")
    );
}

/// The non-stream shapes are byte-identical to what the five sites derived by
/// hand — this function replaces them, it does not change them.
#[test]
fn identity_source_path_reproduces_the_pvc_nfs_and_selector_answers() {
    // A plain `pvc:` source: `/pvc/<name>`.
    assert_eq!(
        identity_source_path(&policy_with(vec![pvc_source("data")]), None)
            .unwrap()
            .as_deref(),
        Some("/pvc/data")
    );
    // An NFS source: the export path.
    let mut nfs = pvc_source("ignored");
    nfs.pvc = None;
    nfs.nfs = Some(crate::backend::NfsVolume {
        server: "nas".into(),
        path: "/mnt/eros/Media".into(),
    });
    assert_eq!(
        identity_source_path(&policy_with(vec![nfs]), None)
            .unwrap()
            .as_deref(),
        Some("/mnt/eros/Media")
    );
    // A selector source with no pin: pathless, as before. (The backup side always
    // passes a per-member pin; the restore side fails closed via
    // `restore_source_path` rather than relying on this.)
    assert_eq!(
        identity_source_path(&policy_with(vec![selector_source(None, vec![])]), None).unwrap(),
        None
    );
    // A zero-source legacy policy: pathless, NOT an error — a working restore must
    // not become a terminal failure on upgrade.
    assert_eq!(
        identity_source_path(&policy_with(vec![]), None).unwrap(),
        None
    );
}

/// A fanned-out child still resolves its OWN member path through the same
/// function, so the selector fan-out keeps the #346 per-member identity.
#[test]
fn identity_source_path_honours_a_fanout_pin() {
    let policy = policy_with(vec![selector_source(
        Some(SourcePathStrategy::PvcNamespacedName),
        vec![],
    )]);
    let pin = SnapshotSourceRef {
        source_index: 0,
        target: SnapshotSourceTarget::Pvc(target("media", "data-1")),
        group: None,
    };
    assert_eq!(
        identity_source_path(&policy, Some(&pin))
            .unwrap()
            .as_deref(),
        Some("/pvc/media/data-1")
    );
}
