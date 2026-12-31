use super::*;
use crate::error::{ReplicationError, SeedError, ValidationError, ValidationResult};

/// A DNS-1123 subdomain (the shape of every Kubernetes object name): non-empty,
/// ≤253 chars, lowercase alphanumerics / `-` / `.`, starting and ending
/// alphanumeric. The structural schema can't express it, so the webhook does.
/// `field` names where the value appears, for an actionable message.
pub fn validate_dns1123_name(value: &str, field: &str) -> ValidationResult {
    if value.is_empty() {
        return Err(ValidationError::MissingRequiredField {
            field: field.to_string(),
        });
    }
    let valid_len = value.len() <= 253;
    let valid_chars = value
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.');
    let valid_edges = value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value.ends_with(|c: char| c.is_ascii_alphanumeric());
    if valid_len && valid_chars && valid_edges {
        Ok(())
    } else {
        Err(ValidationError::InvalidFieldValue {
            field: field.to_string(),
            reason: format!(
                "must be a DNS-1123 subdomain: lowercase letters, digits, '-' or '.', \
                 starting and ending with a letter or digit, at most 253 characters \
                 (got {value:?})"
            ),
        })
    }
}

/// A cloud-IAM backend's `auth` block is well-formed: **exactly one** of
/// `secretRef` or `workloadIdentity` when `auth` is present (both are `Option`
/// because the forms share the `auth` key, so it's a webhook check — the same
/// shape as [`validate_source`]). An absent/empty `auth` is legal: the
/// well-known keys may ride the encryption-password Secret, and an empty block
/// means exactly that. A workload-identity `serviceAccountName` must be a valid
/// object name, or the mover Job would be rejected by the API server later with
/// a far less actionable message. `context` names the backend (e.g.
/// `"s3 backend"`) for the message.
pub fn validate_backend_auth(
    auth: &crate::backend::BackendAuth,
    context: &str,
) -> ValidationResult {
    if auth.secret_ref.is_some() && auth.workload_identity.is_some() {
        return Err(ValidationError::MutuallyExclusive {
            a: "auth.secretRef".to_string(),
            b: "auth.workloadIdentity".to_string(),
            context: context.to_string(),
        });
    }
    if let Some(wi) = &auth.workload_identity {
        validate_dns1123_name(
            &wi.service_account_name,
            &format!("{context} auth.workloadIdentity.serviceAccountName"),
        )?;
    }
    Ok(())
}

/// A backend's `tls` block is internally consistent — every rule the structural
/// schema can't express. A `caBundleRef` must actually name a ConfigMap
/// (`configMapName` was `Option` for API growth, so an empty `caBundleRef: {}`
/// parses fine but would be a silently dead reference), the name must be a
/// valid object name (or every mover run fails at ConfigMap resolution with a
/// far less actionable message), an explicitly-set `key` must not be blank
/// (blank would shadow the `ca.crt` default and never match a real key), and
/// pairing `caBundleRef` with `disableTls: true` is a contradiction: with
/// kopia's `--disable-tls` there is no TLS handshake at all, so the CA could
/// never be consulted. `context` names the backend (e.g. `"s3 backend"`) for
/// the message.
///
/// Deliberately NOT here: `caBundleRef` + `insecureSkipVerify: true` is an
/// admission *warning* ([`super::S3_TLS_SKIP_VERIFY_WARNING`]), never an error
/// — see that constant's doc for why upgrades forbid hardening it.
pub fn validate_backend_tls(tls: &crate::common::TlsConfig, context: &str) -> ValidationResult {
    let Some(ca) = &tls.ca_bundle_ref else {
        return Ok(());
    };
    if tls.disable_tls {
        return Err(ValidationError::MutuallyExclusive {
            a: "tls.caBundleRef".to_string(),
            b: "tls.disableTls".to_string(),
            context: format!(
                "{context}: disableTls means the CA bundle is never used; remove \
                 disableTls, or remove caBundleRef for plain HTTP"
            ),
        });
    }
    match ca.config_map_name.as_deref() {
        None | Some("") => {
            return Err(ValidationError::InvalidFieldValue {
                field: format!("{context} tls.caBundleRef.configMapName"),
                reason: "is required. Fix: set configMapName to the ConfigMap holding \
                         the PEM CA bundle, or remove the caBundleRef block"
                    .to_string(),
            });
        }
        Some(name) => {
            validate_dns1123_name(name, &format!("{context} tls.caBundleRef.configMapName"))?;
        }
    }
    if let Some(key) = &ca.key
        && key.trim().is_empty()
    {
        return Err(ValidationError::InvalidFieldValue {
            field: format!("{context} tls.caBundleRef.key"),
            reason: format!(
                "is blank ({key:?}). Fix: set it to the key holding the PEM CA \
                 bundle, or omit it to use the default \"ca.crt\""
            ),
        });
    }
    Ok(())
}

/// Validate backend *content* the structural schema can't express: the
/// inline-NFS volume on a `Filesystem` backend, the `secretRef` XOR
/// `workloadIdentity` rule on the cloud-IAM backends, Azure's
/// workload-identity prerequisites, the S3 `tls` block's consistency, and every
/// value of a `kopiaServer` block.
pub fn validate_backend(backend: &crate::backend::Backend) -> ValidationResult {
    use crate::backend::BackendParts;
    match backend.parts() {
        BackendParts::Direct(direct) => validate_direct_parts(direct),
        BackendParts::Server(server) => crate::repository::ServerAccess::parse(server)
            .map(|_| ())
            .map_err(|e| crate::error::RouteError::from(e).into()),
    }
}

/// [`validate_backend`] for a field that only accepts storage kopia opens itself.
pub fn validate_direct_backend(backend: &crate::backend::DirectBackend) -> ValidationResult {
    validate_direct_parts(backend.parts())
}

/// The rules both share. Exhaustive `match`, so a new backend must be considered
/// here before it compiles.
fn validate_direct_parts(backend: crate::backend::DirectParts<'_>) -> ValidationResult {
    use crate::backend::{DirectParts, RepoVolume};
    match backend {
        DirectParts::Filesystem(fs) => match &fs.volume {
            Some(RepoVolume::Nfs(nfs)) => validate_nfs_volume(nfs, "filesystem repo"),
            Some(RepoVolume::Pvc(_)) | None => Ok(()),
        },
        DirectParts::S3(s) => {
            if let Some(auth) = &s.auth {
                validate_backend_auth(auth, "s3 backend")?;
            }
            if let Some(tls) = &s.tls {
                validate_backend_tls(tls, "s3 backend")?;
            }
            Ok(())
        }
        DirectParts::Azure(a) => match &a.auth {
            Some(auth) => {
                validate_backend_auth(auth, "azure backend")?;
                // kopia's `--storage-account` is a required flag, and with
                // workload identity there is no Secret to deliver it via the
                // AZURE_STORAGE_ACCOUNT env var (the azure-workload-identity
                // webhook injects only tenant/client/token-file). It must be in
                // the spec, or every mover run fails at kopia flag parsing.
                if auth.workload_identity.is_some() && a.storage_account.is_none() {
                    return Err(ValidationError::InvalidFieldValue {
                        field: "azure backend storageAccount".to_string(),
                        reason: "is required with auth.workloadIdentity. Fix: set \
                                 spec.backend.azure.storageAccount"
                            .to_string(),
                    });
                }
                Ok(())
            }
            None => Ok(()),
        },
        DirectParts::Gcs(g) => match &g.auth {
            Some(auth) => validate_backend_auth(auth, "gcs backend"),
            None => Ok(()),
        },
        DirectParts::Rclone(r) => {
            // kopia's `--rclone-startup-timeout` takes a Go duration; reject a
            // malformed value at admission instead of failing every connect.
            if let Some(t) = &r.startup_timeout
                && crate::duration::parse_go_duration(t).is_none()
            {
                return Err(ValidationError::InvalidFieldValue {
                    field: "rclone backend startupTimeout".to_string(),
                    reason: format!("must be a Go duration like \"30s\" or \"2m\" (got {t:?})"),
                });
            }
            Ok(())
        }
        DirectParts::Gdrive(g) => {
            if g.folder_id.trim().is_empty() {
                return Err(ValidationError::MissingRequiredField {
                    field: "gdrive backend folderId".to_string(),
                });
            }
            Ok(())
        }
        DirectParts::B2(_) | DirectParts::Sftp(_) | DirectParts::WebDav(_) => Ok(()),
    }
}

/// WHICH two-backends-in-one-mover-pod pairing [`backend_pair`] is judging.
/// Each kind picks its own same-storage and mount-collision variants and its
/// [`AuthPairKind`]; an enum (matched exhaustively) so a new pairing cannot be
/// added without deciding what each of its rejections says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairKind {
    /// A `RepositoryReplication`: `a` = the source repository's backend,
    /// `b` = `spec.destination`.
    RepositoryReplication,
    /// A `SnapshotReplication`: `a` = the resolved source, `b` = the resolved
    /// destination. The refs are rendered (`Kind name`) for the same-storage
    /// rejection, which names both.
    SnapshotReplication {
        /// The source reference, rendered as `Kind name`.
        source_ref: String,
        /// The destination reference, rendered the same way.
        destination_ref: String,
    },
    /// A repository `spec.seed`: `a` = the repository's own `spec.backend`,
    /// `b` = `spec.seed.from.backend`.
    Seed,
}

/// The source/destination pair rules every two-backend mover pod shares, in
/// check order: (1) the two must not be the same storage target
/// ([`replication_destination_differs`]); (2) two filesystem backends must not
/// mount at one in-pod path ([`replication_filesystem_mount_collision`]);
/// (3) the credential pair must be safe in one pod
/// ([`validate_replication_auth`]). ACCUMULATES: every failing rule is
/// reported, so the user fixes them all in one apply. `b` names the backend
/// kind in a same-storage rejection.
pub fn backend_pair(
    a: &crate::backend::Backend,
    b: &crate::backend::Backend,
    kind: PairKind,
) -> Vec<ValidationError> {
    let auth_kind = match &kind {
        PairKind::RepositoryReplication | PairKind::SnapshotReplication { .. } => {
            AuthPairKind::Replication
        }
        PairKind::Seed => AuthPairKind::Seed,
    };
    let mut errs = Vec::new();
    if !replication_destination_differs(a, b) {
        let backend = b.kind_str().to_string();
        errs.push(match &kind {
            PairKind::RepositoryReplication => {
                ValidationError::Replication(ReplicationError::ReplicationDestinationSameAsSource {
                    backend,
                })
            }
            PairKind::SnapshotReplication {
                source_ref,
                destination_ref,
            } => ValidationError::Replication(ReplicationError::SnapshotReplicationSameStorage {
                source_ref: source_ref.clone(),
                destination_ref: destination_ref.clone(),
                backend,
            }),
            PairKind::Seed => {
                ValidationError::Seed(SeedError::SeedSourceSameAsRepository { backend })
            }
        });
    }
    if let Some(path) = replication_filesystem_mount_collision(a, b) {
        errs.push(match &kind {
            PairKind::RepositoryReplication | PairKind::SnapshotReplication { .. } => {
                ValidationError::Replication(ReplicationError::ReplicationMountPathCollision {
                    path,
                })
            }
            PairKind::Seed => ValidationError::Seed(SeedError::SeedMountPathCollision { path }),
        });
    }
    if let Err(e) = validate_replication_auth(a, b, auth_kind) {
        errs.push(e);
    }
    errs
}

/// WHICH one-pod credential pairing [`validate_replication_auth`] is judging.
///
/// The rule itself is identical everywhere a single mover pod carries two
/// backends' credentials, so exactly one implementation decides it. Only the
/// FIELD PATHS and the prose differ, and they differ enough to matter: a
/// repository bootstrap rejection that says "destination backend auth" and
/// blames "the replication mover" names a field the author never wrote and a
/// mover that never ran. An enum rather than free-form strings so a new pairing
/// cannot be added without deciding what its rejection says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthPairKind {
    /// A `RepositoryReplication` / `SnapshotReplication` source→destination
    /// pair, carried by one replication mover Job.
    Replication,
    /// A repository's own `spec.backend` paired with its `spec.seed` source,
    /// carried by one seeding Job at bootstrap. Note the argument order this
    /// implies: the `source` argument is the repository being created and the
    /// `destination` argument is the seed it reads FROM.
    Seed,
}

impl AuthPairKind {
    /// Field path for the both-federated, disagreeing-ServiceAccount rejection.
    fn service_account_field(self) -> &'static str {
        match self {
            Self::Replication => "destination auth.workloadIdentity.serviceAccountName",
            Self::Seed => "seed.from.backend auth.workloadIdentity.serviceAccountName",
        }
    }

    /// Field path for the static/workload-identity mix rejection.
    fn auth_field(self) -> &'static str {
        match self {
            Self::Replication => "destination backend auth",
            Self::Seed => "seed.from.backend auth",
        }
    }

    /// The single pod that carries both credential sets, as a noun phrase (also
    /// used possessively, so it must read correctly with a trailing `'s`).
    fn mover(self) -> &'static str {
        match self {
            Self::Replication => "the replication mover",
            Self::Seed => "the seeding mover",
        }
    }

    /// How to name the `source` argument's side in prose.
    fn source_label(self) -> &'static str {
        match self {
            Self::Replication => "the source repository",
            Self::Seed => "this repository",
        }
    }

    /// How to name the `destination` argument's side in prose.
    fn destination_label(self) -> &'static str {
        match self {
            Self::Replication => "the destination",
            Self::Seed => "the seed source",
        }
    }

    /// The pairing itself, for "a same-kind {} pair cannot mix ...".
    fn pair_label(self) -> &'static str {
        match self {
            Self::Replication => "source/destination",
            Self::Seed => "repository/seed-source",
        }
    }
}

/// A `RepositoryReplication`'s source/destination auth pair is safe to run in
/// **one** mover pod. The replicate pod's environment carries the static side's
/// credential Secret (`envFrom`); for a same-kind S3 or Azure pair where exactly
/// one side uses workload identity, the workload-identity side's credential
/// chain reads those same env vars (minio-go's `EnvAWS`; kopia's env-bound azure
/// flags) and would silently authenticate as the *other* side — wrong identity,
/// plausibly wrong permissions, no error. Rejected at admission instead. GCS
/// mixed pairs are safe (the static side's key travels as a `--credentials-file`
/// path, not ambient env). Both-workload-identity pairs must name the same
/// ServiceAccount — a pod runs as exactly one.
///
/// A repository `spec.seed` reuses this VERDICT unchanged — one seeding pod
/// carries both credential sets for exactly the same reason — and passes
/// [`AuthPairKind::Seed`] so the rejection points at `spec.seed.from.backend`
/// and speaks about the seeding Job (issue #380).
pub fn validate_replication_auth(
    source: &crate::backend::Backend,
    destination: &crate::backend::Backend,
    kind: AuthPairKind,
) -> ValidationResult {
    use crate::backend::BackendParts;
    let src_wi = source.workload_identity();
    let dst_wi = destination.workload_identity();
    match (src_wi, dst_wi) {
        (None, None) => Ok(()),
        (Some((a, _)), Some((b, _))) => {
            if a.service_account_name == b.service_account_name {
                Ok(())
            } else {
                Err(ValidationError::InvalidFieldValue {
                    field: kind.service_account_field().to_string(),
                    reason: format!(
                        "{mover} runs as one ServiceAccount, but {src} uses {a:?} \
                         and {dst} uses {b:?}. Fix: use the same ServiceAccount \
                         (with IAM access to both stores)",
                        mover = kind.mover(),
                        src = kind.source_label(),
                        dst = kind.destination_label(),
                        a = a.service_account_name,
                        b = b.service_account_name,
                    ),
                })
            }
        }
        (Some((_, wi_cloud)), None) | (None, Some((_, wi_cloud))) => {
            let static_side = if src_wi.is_some() {
                destination
            } else {
                source
            };
            // The static side's keys sit in the one pod's environment, where the
            // same cloud's ambient credential chain would find them first.
            let conflicts = match static_side.parts() {
                BackendParts::Direct(direct) => direct.ambient_key_cloud() == Some(wi_cloud),
                // A server login is one password, which no cloud credential chain reads.
                BackendParts::Server(_) => false,
            };
            if conflicts {
                Err(ValidationError::InvalidFieldValue {
                    field: kind.auth_field().to_string(),
                    reason: format!(
                        "a {pair} pair cannot mix workloadIdentity with a static \
                         credential Secret: {mover} would authenticate with the \
                         wrong one. Fix: use workloadIdentity on both sides or \
                         static Secrets on both",
                        pair = kind.pair_label(),
                        mover = kind.mover(),
                    ),
                })
            } else {
                Ok(())
            }
        }
    }
}

/// A `RepositoryReplication`'s **destination** credential Secret is reachable from
/// the mover Job. The replicate Job runs in the CR's own namespace and loads the
/// destination backend's keys via `envFrom`, which is namespace-local — a Secret
/// in another namespace can never be read. `RepositoryReplication` deliberately has
/// no `credentialProjection`, so an out-of-namespace destination `auth.secretRef`
/// is a dead reference the Job would hang on (`CreateContainerConfigError`).
/// Reject it at admission with an actionable message instead. An absent
/// `namespace` means "same namespace as the CR" and is always legal; a workload-
/// identity or filesystem destination carries no auth Secret and is unaffected.
/// `cr_namespace` is the replication CR's own namespace.
pub fn validate_replication_destination_secret_namespace(
    destination: &crate::backend::DirectBackend,
    cr_namespace: &str,
) -> ValidationResult {
    let Some(secret_ref) = destination.auth_secret_ref() else {
        return Ok(());
    };
    match secret_ref.namespace.as_deref() {
        Some(ns) if ns != cr_namespace => Err(ValidationError::InvalidFieldValue {
            field: "destination backend auth.secretRef.namespace".to_string(),
            reason: format!(
                "Secret {name:?} is in namespace {ns:?}, but the replication Job runs in \
                 {cr_namespace:?} and can only read Secrets there. Fix: put the destination \
                 Secret in {cr_namespace:?}",
                name = secret_ref.name,
            ),
        }),
        _ => Ok(()),
    }
}
