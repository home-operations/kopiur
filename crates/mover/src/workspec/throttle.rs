//! [`ThrottleSpec`]: repository throttle limits carried to the mover.

use serde::{Deserialize, Serialize};

/// Serializable mirror of [`kopiur_kopia::ThrottleArgs`] for the work spec. The
/// controller fills it from `moverDefaults.throttle`; the mover converts back and
/// runs `kopia repository throttle set` after connecting. ADR-0005 §13(e).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThrottleSpec {
    /// `--upload-bytes-per-second`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_bytes_per_second: Option<i64>,
    /// `--download-bytes-per-second`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_bytes_per_second: Option<i64>,
    /// `--read-requests-per-second`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_ops_per_second: Option<i64>,
    /// `--write-requests-per-second`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_ops_per_second: Option<i64>,
}

impl ThrottleSpec {
    /// Resolve a [`ThrottleSpec`] from a repository's `moverDefaults.throttle`
    /// (ADR-0005 §13(e)). `None`/absent ⇒ an empty spec (the mover skips `throttle
    /// set`). The single mapping the controller uses.
    pub fn from_mover_defaults(
        defaults: Option<&kopiur_api::common::MoverDefaults>,
    ) -> ThrottleSpec {
        match defaults.and_then(|d| d.throttle.as_ref()) {
            Some(t) => ThrottleSpec {
                upload_bytes_per_second: t.upload_bytes_per_second,
                download_bytes_per_second: t.download_bytes_per_second,
                read_ops_per_second: t.read_ops_per_second,
                write_ops_per_second: t.write_ops_per_second,
            },
            None => ThrottleSpec::default(),
        }
    }
}

impl ThrottleSpec {
    /// Whether no limits are set (so the mover skips `throttle set`).
    pub fn is_empty(&self) -> bool {
        self.upload_bytes_per_second.is_none()
            && self.download_bytes_per_second.is_none()
            && self.read_ops_per_second.is_none()
            && self.write_ops_per_second.is_none()
    }

    /// Convert to the kopia client's [`ThrottleArgs`](kopiur_kopia::ThrottleArgs).
    pub fn to_kopia(&self) -> kopiur_kopia::ThrottleArgs {
        kopiur_kopia::ThrottleArgs {
            upload_bytes_per_second: self.upload_bytes_per_second,
            download_bytes_per_second: self.download_bytes_per_second,
            read_ops_per_second: self.read_ops_per_second,
            write_ops_per_second: self.write_ops_per_second,
        }
    }
}
