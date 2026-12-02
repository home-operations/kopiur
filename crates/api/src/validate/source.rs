//! Backup `Source` shape (`pvc` / `pvcSelector` / `nfs` / `stream`), the stream
//! exec/file-name rules shared with restore targets, inline NFS volumes, and PVC
//! access-mode lists.

use crate::backend::NfsVolume;
use crate::common::PvcAccessMode;
use crate::error::{ValidationError, ValidationResult};
use crate::snapshot_policy::{Source, SourceShape, StreamExec, StreamSource};

/// Validate a `pvcSelector`'s shape.
///
/// Two refusals, both structural rather than stylistic:
///
/// * **`namespaceSelector` is rejected outright.** A Pod can only mount
///   PersistentVolumeClaims in its OWN namespace — that is a Kubernetes
///   invariant, not a kopiur limitation. The mover Job runs in the `Snapshot`'s
///   namespace, which is the policy's, so a PVC matched elsewhere could never be
///   mounted. Accepting the field would mean either failing at reconcile with
///   "source PVC not found" or, far worse, silently snapshotting a
///   SAME-NAMED PVC in the policy's own namespace under the matched one's
///   identity. Use one `SnapshotPolicy` per namespace.
/// * **An unusable `matchExpressions` entry is rejected** rather than dropped.
///   The generated schema does not enum-constrain `operator`, so a typo (`in`
///   for `In`) would otherwise be silently discarded — WIDENING the selector, so
///   PVCs the user meant to exclude get backed up. An `In`/`NotIn` with no
///   values renders as `key in ()`, which the API server rejects with a 400 that
///   would abort the whole schedule fire.
fn validate_pvc_selector(selector: &crate::snapshot_policy::PvcSelector) -> ValidationResult {
    if selector
        .namespace_selector
        .as_ref()
        .is_some_and(|n| !n.match_names.is_empty())
    {
        return Err(ValidationError::InvalidFieldValue {
            field: "spec.sources[].pvcSelector.namespaceSelector".to_string(),
            reason: "a backup can only read PVCs in its own namespace. Fix: use one \
                     SnapshotPolicy per namespace (they can share a repository)"
                .to_string(),
        });
    }
    if let Some(ls) = selector.label_selector.as_ref()
        && let Some(exprs) = ls.match_expressions.as_ref()
    {
        for e in exprs {
            match e.operator.as_str() {
                "In" | "NotIn" => {
                    if e.values.as_ref().is_none_or(|v| v.is_empty()) {
                        return Err(ValidationError::InvalidFieldValue {
                            field: format!(
                                "spec.sources[].pvcSelector.labelSelector.matchExpressions[{}]",
                                e.key
                            ),
                            reason: format!(
                                "operator `{}` requires at least one value; an empty list \
                                 renders as `{} {} ()`, which the API server rejects",
                                e.operator,
                                e.key,
                                e.operator.to_lowercase()
                            ),
                        });
                    }
                }
                "Exists" | "DoesNotExist" => {}
                other => {
                    return Err(ValidationError::InvalidFieldValue {
                        field: format!(
                            "spec.sources[].pvcSelector.labelSelector.matchExpressions[{}].operator",
                            e.key
                        ),
                        reason: format!(
                            "`{other}` is not a label-selector operator. Fix: use In, NotIn, \
                             Exists or DoesNotExist"
                        ),
                    });
                }
            }
        }
    }
    Ok(())
}

/// A single backup `Source` is well-formed: **exactly one** of `pvc`,
/// `pvcSelector`, `nfs`, or `stream` is set (ADR §3.3 — modeled as sibling Options
/// because the forms share `sourcePath*` keys, so it's a webhook check, not an
/// enum), and that form's own content is valid.
///
/// The dispatch is an EXHAUSTIVE match over [`SourceShape`] rather than a chain of
/// `if let`s: a fifth source form then cannot compile until it is given content
/// validation here, instead of silently falling through with none.
pub fn validate_source(source: &Source) -> ValidationResult {
    match crate::snapshot_policy::source_shape(source)? {
        SourceShape::Pvc(_) => Ok(()),
        // `pvcSelector` + `sourcePathOverride` is deliberately NOT refused here. It
        // is a footgun, but a pure validator cannot see how many PVCs the selector
        // currently matches, and the two cases differ:
        //
        //  * ONE matched PVC — a working single-volume policy with a custom path.
        //    The override wins at `kopia_source_path`'s first branch, there is no
        //    path COLLISION for `expand_sources` to refuse, the backup is minted
        //    and real snapshots exist there. Refusing it would park the WHOLE
        //    policy on upgrade (`reconcile_inner` validates first and returns on
        //    the first error), stopping retention pruning, adoption, status and the
        //    repository summary along with verification.
        //  * TWO OR MORE — `expand_sources` refuses the RUN via its path-collision
        //    check (N members on one path would merge their histories into one
        //    stream and prune each other), so no further snapshot is minted for
        //    that source.
        //
        // So the broken case IS caught at run time, at the moment it becomes
        // broken, and the working one keeps working. The loud signal there is the
        // refused backup — the failed schedule fire — NOT verification: on a policy
        // that was working, the earlier snapshots still sit at that path, so
        // verification keeps passing. (It fails only where the path never received
        // a backup, which the mover now treats as terminal rather than a false
        // pass, #456.) The `sourcePathOverride` field documentation says so too.
        SourceShape::PvcSelector(selector) => validate_pvc_selector(selector),
        SourceShape::Nfs(nfs) => {
            // `readOnly: false` exists for exactly one purpose — letting the kubelet
            // apply `fsGroup` to the source — and the kubelet does not apply `fsGroup`
            // to in-tree NFS volumes at all. So on NFS it buys nothing and only makes
            // the export writable to the mover. Reject it rather than ship a knob that
            // silently does the opposite of what its user wants.
            if !crate::snapshot_policy::source_read_only(source) {
                return Err(ValidationError::InvalidFieldValue {
                    field: "spec.sources[].readOnly".to_string(),
                    reason: "readOnly: false is not supported on an nfs source (fsGroup does \
                             not apply to NFS). Fix: remove readOnly, and grant access with \
                             mover.podSecurityContext supplementalGroups or \
                             mover.securityContext runAsUser matching the export's owner"
                        .to_string(),
                });
            }
            validate_nfs_volume(nfs, "snapshot source")
        }
        SourceShape::Stream(stream) => validate_stream_source(source, stream),
    }
}

/// A `stream` source is well-formed: a safe single-segment `fileName`, a runnable
/// `command`, a non-empty `podSelector`, a parseable `timeout`, and none of the
/// PVC-only knobs that cannot mean anything without a mounted volume.
fn validate_stream_source(source: &Source, stream: &StreamSource) -> ValidationResult {
    validate_stream_file_name("spec.sources[].stream.fileName", &stream.file_name)?;
    validate_stream_exec("spec.sources[].stream.workloadExec", &stream.workload_exec)?;

    // PVC-only knobs. A stream source mounts nothing, so `readOnly` has no volume to
    // apply to, `acknowledgeLiveMutation` acknowledges a mutation that cannot happen,
    // and `sourcePathStrategy` derives a path from a PVC that does not exist.
    //
    // CRITICALLY, two of these carry a SCHEMA DEFAULT (`readOnly: true`,
    // `sourcePathStrategy: PvcName`), which the API server materializes onto every
    // source before admission ever sees it. So `is_some()` is NOT a signal that the
    // user wrote the field — on a stream source it is always true, and checking it
    // rejects every valid policy. Reject only the values that would actually MEAN
    // something; a materialized default is inert and indistinguishable from absence.
    if source.read_only == Some(false) {
        return Err(ValidationError::InvalidFieldValue {
            field: "spec.sources[].readOnly".to_string(),
            reason: "readOnly: false does not apply to a stream source, which mounts no \
                     volume. Fix: remove readOnly"
                .to_string(),
        });
    }
    if source.acknowledge_live_mutation.is_some() {
        return Err(ValidationError::InvalidFieldValue {
            field: "spec.sources[].acknowledgeLiveMutation".to_string(),
            reason: "acknowledgeLiveMutation does not apply to a stream source, which mounts \
                     no volume. Fix: remove acknowledgeLiveMutation"
                .to_string(),
        });
    }
    // Same materialized-default reasoning: only a NON-default strategy is a real
    // request. `PvcName` is what the API server stamps on everything.
    if source
        .source_path_strategy
        .is_some_and(|s| s != crate::snapshot_policy::SourcePathStrategy::PvcName)
    {
        return Err(ValidationError::InvalidFieldValue {
            field: "spec.sources[].sourcePathStrategy".to_string(),
            reason: "sourcePathStrategy only applies to a pvcSelector source. Fix: remove it; \
                     to change a stream source's path (/stream/<fileName>), set \
                     sourcePathOverride"
                .to_string(),
        });
    }
    Ok(())
}

/// `fileName` is ONE safe path segment.
///
/// Security-relevant, not cosmetic: kopia stores the `--stdin-file` value verbatim as
/// the snapshot entry's name and does not sanitize it, so an entry named `../x` makes
/// a later `kopia restore <id> <dir>` write OUTSIDE `<dir>` (verified against kopia
/// 0.23.1). An empty value is worse still — kopia then ignores stdin entirely and
/// tries to snapshot the source path from the mover's own filesystem.
pub fn validate_stream_file_name(field: &str, name: &str) -> ValidationResult {
    let bad = name.is_empty()
        || name.contains('/')
        || name == "."
        || name == ".."
        || name.contains('\0')
        || name.chars().any(|c| c.is_control());
    if bad {
        return Err(ValidationError::InvalidFieldValue {
            field: field.to_string(),
            reason: format!(
                "`{name}` is not a usable file name. Fix: give a single file name (e.g. \
                 `postgres.sql`): not empty, no `/`, not `.` or `..`, no control characters"
            ),
        });
    }
    Ok(())
}

/// A [`StreamExec`] is runnable: a non-empty argv, a selector that identifies
/// something, and a parseable timeout. Shared by the backup source and the restore
/// target so both reject the same mistakes with the same words.
pub fn validate_stream_exec(field: &str, exec: &StreamExec) -> ValidationResult {
    if exec.command.is_empty() {
        return Err(ValidationError::InvalidFieldValue {
            field: format!("{field}.command"),
            reason: "is empty. Fix: give the command to run, e.g. [\"sh\", \"-ec\", \
                     \"pg_dumpall -U postgres\"] (it runs without a shell)"
                .to_string(),
        });
    }
    if exec.command.iter().all(|a| a.trim().is_empty()) {
        return Err(ValidationError::InvalidFieldValue {
            field: format!("{field}.command"),
            reason: "the command is entirely blank; element 0 must name the program to run"
                .to_string(),
        });
    }
    let selector_empty = exec
        .pod_selector
        .match_labels
        .as_ref()
        .is_none_or(|m| m.is_empty())
        && exec
            .pod_selector
            .match_expressions
            .as_ref()
            .is_none_or(|e| e.is_empty());
    if selector_empty {
        return Err(ValidationError::InvalidFieldValue {
            field: format!("{field}.podSelector"),
            reason: "is empty, so it matches every pod in the namespace. Fix: set \
                     matchLabels/matchExpressions for the one pod to run the command in"
                .to_string(),
        });
    }
    if let Some(t) = &exec.timeout
        && crate::duration::parse_go_duration(t).is_none()
    {
        return Err(ValidationError::InvalidFieldValue {
            field: format!("{field}.timeout"),
            reason: format!("`{t}` is not a Go duration. Use forms like `30m`, `2h`, `90s`"),
        });
    }
    Ok(())
}

/// An inline [`NfsVolume`] is well-formed: a non-empty server and an absolute
/// export path. The structural schema can't express either, so the webhook does.
/// `context` names where it appears (e.g. `"snapshot source"`, `"filesystem repo"`)
/// for an actionable message.
pub fn validate_nfs_volume(nfs: &NfsVolume, context: &str) -> ValidationResult {
    if nfs.server.trim().is_empty() {
        return Err(ValidationError::MissingRequiredField {
            field: format!("{context} nfs.server"),
        });
    }
    if !nfs.path.starts_with('/') {
        return Err(ValidationError::InvalidFieldValue {
            field: format!("{context} nfs.path"),
            reason: format!(
                "must be an absolute export path beginning with '/' (got {:?})",
                nfs.path
            ),
        });
    }
    Ok(())
}

/// Validate a PVC access-modes list wherever one appears (`spec.staging.accessModes`,
/// `restore.target.pvc.accessModes`). Three rules, one place, both callers (webhook
/// at admission, controller defensively):
///
///   * every entry must be canonical — an [`PvcAccessMode::Unknown`] value is either
///     a legacy stored string from before schema enforcement or a typo, and no PVC
///     could ever be provisioned from it;
///   * no duplicates;
///   * `ReadWriteOncePod` must be the **sole** mode — the apiserver rejects the
///     combination at PVC-create time, so catching it here fails at admission with
///     the reason instead of wedging the first run in a create-retry loop.
///
/// `field` names the exact path for the message. Accumulates so every bad entry is
/// reported in one apply.
pub fn validate_access_modes(field: &str, modes: &[PvcAccessMode]) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (i, mode) in modes.iter().enumerate() {
        if let PvcAccessMode::Unknown(value) = mode {
            errs.push(ValidationError::InvalidFieldValue {
                field: format!("{field}[{i}]"),
                reason: format!(
                    "{value:?} is not a Kubernetes access mode. Fix: use one of: {}",
                    PvcAccessMode::CANONICAL.join(", ")
                ),
            });
        }
        if !seen.insert(mode.mode_str().to_string()) {
            errs.push(ValidationError::InvalidFieldValue {
                field: format!("{field}[{i}]"),
                reason: format!(
                    "duplicate access mode {:?}; list each mode at most once",
                    mode.mode_str()
                ),
            });
        }
    }
    if modes.len() > 1
        && modes
            .iter()
            .any(|m| matches!(m, PvcAccessMode::ReadWriteOncePod))
    {
        errs.push(ValidationError::InvalidFieldValue {
            field: field.to_string(),
            reason: "ReadWriteOncePod cannot be combined with other access modes. Fix: use \
                     ReadWriteOncePod alone, or drop it"
                .to_string(),
        });
    }
    errs
}
