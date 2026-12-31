//! `spec.parameters.blobRetention` (#332).

use crate::error::ValidationError;

/// kopia's minimum blob-retention period, straight from its own `Validate()`:
/// "invalid retention-period, the minimum required is 1-day and there is no maximum limit".
const MIN_RETENTION_PERIOD: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// `spec.parameters.blobRetention` rules (#332).
///
/// Three classes of rule, all of which turn a guaranteed *runtime* failure into an admission
/// error:
///
/// - **Backend applicability.** On a backend without object lock, `set-parameters` does not
///   no-op — it hard-fails with `blob-retention: unsupported put-blob option`. Since the
///   bootstrap re-runs it on every reconcile, declaring retention on such a backend would
///   produce a recurring Warning event and permanently diverged status, forever.
/// - **Grammar and range.** The period must parse and clear kopia's 1-day floor.
/// - **Applicability to `mode: ReadOnly`**, exactly as for `epoch`.
///
/// Deliberately NOT checked: whether the period exceeds the full-maintenance interval. kopia
/// only enforces that when `--extend-object-locks` is on (`CheckExtendRetention` returns
/// early otherwise), and kopiur does not set that flag — so such a guard would reject
/// configurations kopia accepts.
pub(super) fn validate_blob_retention(
    retention: Option<&crate::repository::BlobRetention>,
    mode: crate::common::RepositoryMode,
    backend: &crate::backend::Backend,
    context: &str,
) -> Vec<ValidationError> {
    use crate::backend::Backend;
    let mut errs = Vec::new();
    let Some(retention) = retention else {
        return errs;
    };
    let field = format!("{context} spec.parameters.blobRetention");

    if !mode.allows_writes() {
        errs.push(ValidationError::InvalidFieldValue {
            field: field.clone(),
            reason: "a ReadOnly repository cannot apply blob retention. Fix: set \
                     blobRetention on the cluster that owns the repository (mode: ReadWrite)"
                .to_string(),
        });
    }

    // Exhaustive on purpose: a new Backend variant must be classified here before it
    // compiles, rather than silently inheriting "supported" and hard-failing at runtime.
    let supported = match backend {
        Backend::S3(_) | Backend::Azure(_) | Backend::Gcs(_) => true,
        Backend::B2(_)
        | Backend::Filesystem(_)
        | Backend::Sftp(_)
        | Backend::WebDav(_)
        | Backend::Rclone(_)
        | Backend::Gdrive(_)
        | Backend::KopiaServer(_) => false,
    };
    if !supported {
        errs.push(ValidationError::InvalidFieldValue {
            field: field.clone(),
            reason: format!(
                "the {} backend does not support object lock. Fix: remove \
                 spec.parameters.blobRetention, or use an S3, Azure, or GCS bucket created \
                 with object lock enabled",
                backend.kind_str()
            ),
        });
    }

    // Only the window variants carry a period; `Disabled` has nothing to check, and kopia
    // short-circuits `--retention-mode=none` before its own validation.
    let Some(window) = retention.window() else {
        return errs;
    };
    let period_field = format!("{field}.{}.period", retention.kind_str().to_lowercase());
    match crate::duration::parse_go_duration(&window.period) {
        None => errs.push(ValidationError::InvalidFieldValue {
            field: period_field,
            reason: format!(
                "{:?} is not a valid duration. Fix: use a Go-style duration of whole \
                 h, m, or s units, like 720h or 2h30m — write 30 days as 720h, not 30d",
                window.period
            ),
        }),
        // Same 292-year ceiling as the epoch durations, and for the same reason: kopia stores
        // this as an i64 nanosecond count, and the drift comparator compares in those units.
        Some(d) if i64::try_from(d.as_nanos()).is_err() => {
            errs.push(ValidationError::InvalidFieldValue {
                field: period_field,
                reason: format!(
                    "{:?} is too large (the maximum is about 292 years)",
                    window.period
                ),
            });
        }
        Some(d) if d < MIN_RETENTION_PERIOD => {
            errs.push(ValidationError::InvalidFieldValue {
                field: period_field,
                reason: format!(
                    "{:?} is below kopia's minimum of 1 day. Fix: use 24h or more",
                    window.period
                ),
            });
        }
        Some(_) => {}
    }
    errs
}
