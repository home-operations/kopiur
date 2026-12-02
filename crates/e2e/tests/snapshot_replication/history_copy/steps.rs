//! Assertion blocks of the history-copy scenario, extracted so the scenario
//! reads as its numbered steps. Pure checks on already-fetched values — no API
//! calls happen here, so the scenario's call/wait sequence is unchanged.

use super::*;

/// Step 3: the per-slot mover Job's inline work spec is the controller↔mover
/// seam — operation `snapshotReplicate` with the RESOLVED destination, every
/// optional knob elided at its default, and both merged throttle blocks on
/// their own connection.
pub(super) fn assert_srepl_work_spec(job: &Job, repo_src: &str, repo_dst: &str) {
    let spec = work_spec_json_from_job(job);
    let op = spec
        .pointer("/operation/snapshotReplicate")
        .unwrap_or_else(|| panic!("work spec must carry operation.snapshotReplicate: {spec}"));
    assert_eq!(
        op.pointer("/destinationRepository/kind")
            .and_then(|v| v.as_str()),
        Some("Repository"),
        "op: {op}"
    );
    assert_eq!(
        op.pointer("/destinationRepository/name")
            .and_then(|v| v.as_str()),
        Some(repo_dst),
        "op: {op}"
    );
    assert!(
        op.pointer("/destinationRepository/uid")
            .and_then(|v| v.as_str())
            .is_some_and(|u| !u.is_empty()),
        "the resolved destination uid rides the wire (copy-CR label input): {op}"
    );
    assert_eq!(
        op.pointer("/sourceRepository/name")
            .and_then(|v| v.as_str()),
        Some(repo_src),
        "op: {op}"
    );
    assert!(
        op.get("destination").is_some(),
        "the destination backend connect block must ride the wire: {op}"
    );
    // Defaults are ELIDED on the wire (serde skip_serializing_if) — an
    // unexpected key here means a default silently changed shape.
    for absent in [
        "include",
        "exclude",
        "latestOnly",
        "parallel",
        "policies",
        "pruning",
    ] {
        assert!(
            op.get(absent).is_none(),
            "unset knob {absent} must be elided from the wire: {op}"
        );
    }
    // Both merged throttle blocks ride the wire, one per connection: the SOURCE
    // side on the work spec's own `throttle`, the DESTINATION side on the op's
    // `destinationThrottle`. Each must show the CR's override AND the knob its
    // own repository defaulted — and NOT the other repository's knobs, which is
    // how a crossed-sides merge would show up.
    let src_throttle = spec
        .get("throttle")
        .unwrap_or_else(|| panic!("work spec must carry the merged SOURCE throttle: {spec}"));
    assert_eq!(
        src_throttle
            .get("downloadBytesPerSecond")
            .and_then(|v| v.as_u64()),
        Some(209715200),
        "the CR's source override wins: {src_throttle}"
    );
    assert_eq!(
        src_throttle
            .get("readOpsPerSecond")
            .and_then(|v| v.as_u64()),
        Some(10000),
        "the SOURCE repo's moverDefaults knob survives the partial override: {src_throttle}"
    );
    assert!(
        src_throttle.get("uploadBytesPerSecond").is_none(),
        "the DESTINATION repo's upload default must not cross into the source: {src_throttle}"
    );
    let dst_throttle = op
        .get("destinationThrottle")
        .unwrap_or_else(|| panic!("op must carry the merged DESTINATION throttle: {op}"));
    assert_eq!(
        dst_throttle
            .get("uploadBytesPerSecond")
            .and_then(|v| v.as_u64()),
        Some(209715200),
        "the CR's destination override wins: {dst_throttle}"
    );
    assert_eq!(
        dst_throttle
            .get("writeOpsPerSecond")
            .and_then(|v| v.as_u64()),
        Some(10000),
        "the DESTINATION repo's moverDefaults knob survives: {dst_throttle}"
    );
    assert!(
        dst_throttle.get("readOpsPerSecond").is_none(),
        "the SOURCE repo's readOps default must not cross into the destination: {dst_throttle}"
    );
}

/// Step 5: one copy CR's full label/spec/status contract (origin=replicated,
/// destination pin, Delete ownership, copiedFrom lineage, no ownerReference).
/// Returns the copy's `copiedFrom.sourceManifestId`.
pub(super) fn assert_copy_row_contract(row: &Snapshot, repo_src: &str, repo_dst: &str) -> String {
    let v = serde_json::to_value(row).unwrap_or_default();
    let name = row.name_any();
    // Labels at birth: the dest manifest id label matches the status id.
    let dest_id = snapshot_kopia_id(row);
    assert!(
        !dest_id.is_empty(),
        "{name}: copy owns a dest kopia id: {v}"
    );
    assert_eq!(
        row.labels().get(SNAPSHOT_ID_LABEL).map(String::as_str),
        Some(dest_id.as_str()),
        "{name}: SNAPSHOT_ID_LABEL must match status.snapshot.kopiaSnapshotID: {v}"
    );
    // Spec: destination pin at create + Delete ownership, never a policy child.
    assert_eq!(
        v.pointer("/spec/repository/kind").and_then(|x| x.as_str()),
        Some("Repository"),
        "{name}: {v}"
    );
    assert_eq!(
        v.pointer("/spec/repository/name").and_then(|x| x.as_str()),
        Some(repo_dst),
        "{name}: the spec.repository pin must name the DESTINATION: {v}"
    );
    assert_eq!(
        v.pointer("/spec/deletionPolicy").and_then(|x| x.as_str()),
        Some("Delete"),
        "{name}: a copy CR owns its migrated manifest: {v}"
    );
    assert!(
        v.pointer("/spec/policyRef").is_none(),
        "{name}: a copy CR is never a policy child: {v}"
    );
    // Status: terminal, replicated, with copiedFrom lineage.
    assert_eq!(
        v.pointer("/status/phase").and_then(|x| x.as_str()),
        Some("Succeeded"),
        "{name}: {v}"
    );
    assert_eq!(
        v.pointer("/status/origin").and_then(|x| x.as_str()),
        Some("replicated"),
        "{name}: {v}"
    );
    assert_eq!(
        v.pointer("/status/copiedFrom/repository/name")
            .and_then(|x| x.as_str()),
        Some(repo_src),
        "{name}: copiedFrom names the SOURCE repository: {v}"
    );
    assert!(
        v.pointer("/status/copiedFrom/startTime")
            .and_then(|x| x.as_str())
            .is_some_and(|t| !t.is_empty()),
        "{name}: copiedFrom carries the manifest startTime: {v}"
    );
    let src_id = copied_from_source_id(row);
    assert!(
        !src_id.is_empty(),
        "{name}: copiedFrom.sourceManifestId: {v}"
    );
    // No ownerReferences: deleting the SnapshotReplication never GCs copies.
    assert!(
        v.pointer("/metadata/ownerReferences").is_none(),
        "{name}: copy CRs must carry NO ownerReference: {v}"
    );
    src_id
}
