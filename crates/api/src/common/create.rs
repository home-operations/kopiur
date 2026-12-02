//! Repository create-time blocks: encryption, credential projection, `CreateBehavior`, ECC.

use crate::common::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Repository encryption settings.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Encryption {
    /// Repository password, always a Secret reference (never inline).
    pub password_secret_ref: SecretKeyRef,
}

/// Opt-in projection of a repository's credential `Secret`(s) into each mover Job's namespace.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CredentialProjection {
    /// Copy the repository's credential Secret(s) into the namespace of each mover Job; off by default.
    #[serde(default)]
    pub enabled: bool,
}

/// Behavior when the repository does not yet exist.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateBehavior {
    /// Create the repository if it does not exist yet — on by default. Repository
    /// create/connect is idempotent: pointing `create` at an already-initialized
    /// repository just connects to it (it never re-creates or clobbers), so the
    /// only effect of the default is that a genuinely-absent repository is
    /// bootstrapped instead of erroring. Set `false` for a strictly read-only or
    /// externally-managed repository the operator must never create.
    #[serde(default = "default_true")]
    #[schemars(default = "default_true")]
    pub enabled: bool,
    /// kopia encryption algorithm for a freshly-created repository (creation-time only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption: Option<String>,
    /// kopia object splitter for a freshly-created repository (creation-time only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub splitter: Option<String>,
    /// kopia content hash algorithm for a freshly-created repository (creation-time only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Reed-Solomon ECC parity for a freshly-created repository (creation-time only, immutable after).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ecc: Option<Ecc>,
}

impl Default for CreateBehavior {
    /// Mirrors the serde/schema default: create-on-first-use is on.
    fn default() -> Self {
        CreateBehavior {
            enabled: true,
            encryption: None,
            splitter: None,
            hash: None,
            ecc: None,
        }
    }
}

/// Whether the operator should create the repository when it does not yet exist.
///
/// Pure resolver shared by the controller and tests so the "absent means create"
/// default cannot fork: an absent `spec.create` resolves to `true` (create on
/// first use), and an explicit `create.enabled` is honored as written. Repository
/// create/connect is idempotent, so create-on is the least-surprise default; set
/// `create.enabled: false` to opt out.
///
/// ```
/// use kopiur_api::common::{create_enabled, CreateBehavior};
///
/// assert!(create_enabled(None)); // absent → create on
/// assert!(create_enabled(Some(&CreateBehavior::default())));
/// let off = CreateBehavior { enabled: false, ..CreateBehavior::default() };
/// assert!(!create_enabled(Some(&off)));
/// ```
pub fn create_enabled(create: Option<&CreateBehavior>) -> bool {
    create.map(|c| c.enabled).unwrap_or(true)
}

/// Reed-Solomon error-correcting-code parity for a freshly-created repository.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Ecc {
    /// ECC algorithm, e.g. `REED-SOLOMON-CRC32` (`--ecc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub algorithm: Option<String>,
    /// Parity overhead as a percentage (`--ecc-overhead-percent`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overhead_percent: Option<i64>,
}
