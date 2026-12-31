//! [`KopiaErrorClass`]: the coarse, stderr-derived classification of a kopia
//! failure that drives the retry decision, its stable labels and condition
//! summaries, and the two stderr predicates that refine a classification
//! (uninitialized-vs-missing, skipped-unchanged).

use std::fmt;

/// A best-effort classification of a kopia failure, derived by inspecting the
/// captured stderr. This is intentionally coarse — it exists to drive the
/// "should we retry?" decision in the mover, not to be exhaustive. Unknown
/// failures map to [`KopiaErrorClass::Unknown`] and are treated as
/// non-retryable by default.
///
/// Classification reads kopia's stderr; the class then drives the retry hint and
/// round-trips through its stable label:
///
/// ```
/// use kopiur_kopia::KopiaErrorClass;
///
/// // A backend down / unreachable error is transient → worth a retry.
/// let class = KopiaErrorClass::classify("ERROR error connecting to repository: dial tcp");
/// assert_eq!(class, KopiaErrorClass::RepositoryUnavailable);
/// assert!(class.is_retryable());
///
/// // A wrong repository password is not retryable without a config change.
/// let auth = KopiaErrorClass::classify("invalid repository password");
/// assert_eq!(auth, KopiaErrorClass::AuthFailure);
/// assert!(!auth.is_retryable());
///
/// // The stable label round-trips through from_label/as_str.
/// assert_eq!(class.as_str(), "RepositoryUnavailable");
/// assert_eq!(KopiaErrorClass::from_label("RepositoryUnavailable"), class);
/// // An unrecognized label degrades to Unknown.
/// assert_eq!(KopiaErrorClass::from_label("bogus"), KopiaErrorClass::Unknown);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KopiaErrorClass {
    /// Repository could not be reached / opened (network, backend down,
    /// bad endpoint). Typically transient → retry.
    RepositoryUnavailable,
    /// Authentication / password / credential failure (wrong repository
    /// password). Not retryable without a config change.
    AuthFailure,
    /// The storage backend **denied access** to the bucket/container/object
    /// (e.g. S3/B2/GCS "Access Denied", HTTP 403). The credentials usually
    /// authenticate fine but lack permission — or the bucket/path doesn't exist
    /// and the backend masks that as access-denied (RustFS/S3 do this). Not
    /// retryable without a credentials/permission/bucket fix.
    AccessDenied,
    /// The repository **path is not writable by this process** — e.g. a
    /// filesystem repo whose PVC/NFS export is not writable by the operator's
    /// UID ("permission denied" / EACCES when connecting or creating). Not
    /// retryable without fixing ownership/mode.
    PermissionDenied,
    /// The requested source path / snapshot / target was not found.
    NotFound,
    /// A repository lock is held by another writer. Often transient → retry.
    Locked,
    /// Source filesystem error during upload (I/O, prepare failure).
    SourceError,
    /// A kopia **repository server** refused the login or the operation: a wrong
    /// password, an unknown user, or a missing access rule. Only on server connections;
    /// see [`ServerDenial`](super::ServerDenial) for telling them apart. Not retryable
    /// without a change to the login or to the server's access rules.
    ServerAccessDenied,
    /// The certificate a kopia **repository server** presents is not the one this
    /// connection trusts. Only on server connections: against a storage backend the same
    /// TLS texts stay [`Self::RepositoryUnavailable`]. Not retryable, because either the
    /// trust settings are wrong or something else is answering.
    ServerCertificateUntrusted,
    /// The operation needs the repository's storage, which a kopia **repository
    /// server** does not hand out (maintenance, throttling, `sync-to`, …). Not
    /// retryable: it never works on this connection.
    UnsupportedOnServer,
    /// Anything we could not classify.
    Unknown,
}

impl KopiaErrorClass {
    /// Every class, so a table that must cover all of them cannot miss a new one.
    pub const ALL: [KopiaErrorClass; 11] = [
        KopiaErrorClass::RepositoryUnavailable,
        KopiaErrorClass::AuthFailure,
        KopiaErrorClass::AccessDenied,
        KopiaErrorClass::PermissionDenied,
        KopiaErrorClass::NotFound,
        KopiaErrorClass::Locked,
        KopiaErrorClass::SourceError,
        KopiaErrorClass::ServerAccessDenied,
        KopiaErrorClass::ServerCertificateUntrusted,
        KopiaErrorClass::UnsupportedOnServer,
        KopiaErrorClass::Unknown,
    ];

    /// Stable string form for status fields / metrics labels.
    pub fn as_str(&self) -> &'static str {
        match self {
            KopiaErrorClass::RepositoryUnavailable => "RepositoryUnavailable",
            KopiaErrorClass::AuthFailure => "AuthFailure",
            KopiaErrorClass::AccessDenied => "AccessDenied",
            KopiaErrorClass::PermissionDenied => "PermissionDenied",
            KopiaErrorClass::NotFound => "NotFound",
            KopiaErrorClass::Locked => "Locked",
            KopiaErrorClass::SourceError => "SourceError",
            KopiaErrorClass::ServerAccessDenied => "ServerAccessDenied",
            KopiaErrorClass::ServerCertificateUntrusted => "ServerCertificateUntrusted",
            KopiaErrorClass::UnsupportedOnServer => "UnsupportedOnServer",
            KopiaErrorClass::Unknown => "Unknown",
        }
    }

    /// Inverse of [`as_str`](Self::as_str): reconstruct the class from its stable
    /// label. Used when only the persisted string is available (the controller
    /// reads `result.failure.kopiaErrorClass` from a bootstrap Job's ConfigMap).
    /// An unrecognized label maps to [`KopiaErrorClass::Unknown`].
    pub fn from_label(s: &str) -> KopiaErrorClass {
        match s {
            "RepositoryUnavailable" => KopiaErrorClass::RepositoryUnavailable,
            "AuthFailure" => KopiaErrorClass::AuthFailure,
            "AccessDenied" => KopiaErrorClass::AccessDenied,
            "PermissionDenied" => KopiaErrorClass::PermissionDenied,
            "NotFound" => KopiaErrorClass::NotFound,
            "Locked" => KopiaErrorClass::Locked,
            "SourceError" => KopiaErrorClass::SourceError,
            "ServerAccessDenied" => KopiaErrorClass::ServerAccessDenied,
            "ServerCertificateUntrusted" => KopiaErrorClass::ServerCertificateUntrusted,
            "UnsupportedOnServer" => KopiaErrorClass::UnsupportedOnServer,
            _ => KopiaErrorClass::Unknown,
        }
    }

    /// A **stable**, volatile-free one-line summary of what this class means and
    /// how to fix it, suitable for a status *condition message*.
    ///
    /// Unlike `KopiaError::to_string` (which embeds the kopia stderr tail — and
    /// thus a per-attempt-random temp filename like `.shards.tmp.<hex>`), this is
    /// byte-identical across repeated failures of the same class. The controller
    /// uses it for the persisted condition so that re-writing an unchanged Failed
    /// status is a true no-op (no resourceVersion bump → no self-triggered
    /// reconcile). The full, volatile detail still goes to the Warning Event.
    pub fn summary(&self) -> &'static str {
        match self {
            KopiaErrorClass::RepositoryUnavailable => {
                "repository backend is unreachable; check the endpoint/network and retry"
            }
            KopiaErrorClass::AuthFailure => {
                "repository password was rejected; check the encryption password Secret \
                 (the KOPIA_PASSWORD key)"
            }
            KopiaErrorClass::AccessDenied => {
                "the storage backend denied access; check the credentials Secret and that the \
                 bucket/container/path exists"
            }
            KopiaErrorClass::PermissionDenied => {
                "repository path is not writable by the operator's UID; fix ownership/mode on the \
                 backing PVC or NFS export"
            }
            KopiaErrorClass::NotFound => {
                "the repository path, snapshot, or target was not found; check the backend \
                 path/prefix"
            }
            KopiaErrorClass::Locked => {
                "a repository lock is held by another writer; it usually clears on retry"
            }
            KopiaErrorClass::SourceError => {
                "could not read the source volume during upload; check the volume and the mover \
                 Job logs"
            }
            KopiaErrorClass::ServerAccessDenied => {
                "the kopia server denied access; check the login's username, hostname and \
                 password Secret, and that the server's access rules allow both snapshots \
                 and policies for this identity"
            }
            KopiaErrorClass::ServerCertificateUntrusted => {
                "the kopia server's certificate is not trusted; pin the fingerprint of the \
                 certificate it serves now, or trust the CA that signed it for this host name"
            }
            KopiaErrorClass::UnsupportedOnServer => {
                "a kopia server does not offer this operation; run it where the repository's \
                 storage is connected directly"
            }
            KopiaErrorClass::Unknown => {
                "unknown repository error; see the mover Job logs and status.failure"
            }
        }
    }

    /// Whether re-running the same operation later might succeed without any
    /// configuration change. This is the operator's default retry hint; the
    /// caller may override it with policy.
    pub fn is_retryable(&self) -> bool {
        match self {
            KopiaErrorClass::RepositoryUnavailable
            | KopiaErrorClass::Locked
            | KopiaErrorClass::SourceError => true,
            KopiaErrorClass::AuthFailure
            | KopiaErrorClass::AccessDenied
            | KopiaErrorClass::PermissionDenied
            | KopiaErrorClass::NotFound
            | KopiaErrorClass::ServerAccessDenied
            | KopiaErrorClass::ServerCertificateUntrusted
            | KopiaErrorClass::UnsupportedOnServer
            | KopiaErrorClass::Unknown => false,
        }
    }

    /// [`Self::classify`] for a command that went to a kopia repository server. Every
    /// text the server and its transport use themselves gets a server class; anything
    /// else is read like a direct connection's. Sessions pick the right one themselves.
    ///
    /// Two texts also occur in errors of the server's own storage, which it passes
    /// through and which the login cannot fix. Those keep their storage class: kopia
    /// writes `access denied` where S3 writes `Access Denied`, and only a failed
    /// handshake with the server itself says `authentication handshake failed`.
    pub fn classify_from_server(stderr: &str) -> KopiaErrorClass {
        if stderr.contains("supported only on direct repository")
            || stderr.contains("only supports directly-connected repositories")
        {
            KopiaErrorClass::UnsupportedOnServer
        } else if stderr.contains("access denied") {
            KopiaErrorClass::ServerAccessDenied
        } else if stderr.contains("authentication handshake failed")
            && (stderr.contains("x509: ")
                || stderr.contains("can't find certificate matching SHA256 fingerprint"))
        {
            KopiaErrorClass::ServerCertificateUntrusted
        } else {
            Self::classify(stderr)
        }
    }

    /// Best-effort classification from captured stderr text. Matches against
    /// substrings kopia is observed to emit (kopia 0.23). Order matters: more
    /// specific checks come first.
    pub fn classify(stderr: &str) -> KopiaErrorClass {
        let s = stderr.to_ascii_lowercase();
        if s.contains("invalid repository password")
            || s.contains("incorrect password")
            || s.contains("unable to derive")
        {
            KopiaErrorClass::AuthFailure
        } else if s.contains("access denied")
            || s.contains("accessdenied")
            || s.contains("forbidden")
            || s.contains("not authorized")
        {
            // Backend authorization (e.g. S3 "Access Denied"). Checked before the
            // generic permission/not-found arms because the backend phrasing is
            // specific and the fix (creds/bucket) is distinct.
            KopiaErrorClass::AccessDenied
        } else if s.contains("permission denied")
            || s.contains("operation not permitted")
            || s.contains("eacces")
            // EROFS: the repository path is on a read-only mount. Not writable for
            // the same practical reason as EACCES, and just as permanent — and it
            // must be checked BEFORE the Locked arm: kopia's EROFS errors arrive
            // wrapped in a Go stack whose frames mention "lock" (the
            // populator-fanout flake was reported as `class Locked`, retryable, so
            // the Job's backoff re-ran a doomed restore).
            || s.contains("read-only file system")
        {
            // Local repo path not writable by our UID. Checked before SourceError
            // (which used to absorb "permission denied" and wrongly mark it
            // retryable) and before NotFound.
            KopiaErrorClass::PermissionDenied
        } else if s.contains("repository is locked")
            || s.contains("another process")
            || s.contains("lock")
        {
            KopiaErrorClass::Locked
        } else if s.contains("no such file or directory")
            || s.contains("not found")
            || s.contains("does not exist")
            || s.contains("unable to find snapshot")
            // kopia's `repo.ErrRepositoryNotInitialized` ("repository not initialized
            // in the provided storage") — an *empty* backend with no kopia repo at the
            // prefix. The CLI wraps it as `error connecting to repository: repository
            // not initialized ...`, so it MUST be matched here, ahead of the
            // RepositoryUnavailable arm, or an uninitialized repo is misread as an
            // unreachable backend. Classifying it `NotFound` is what lets the mover
            // surface the actionable `RepositoryNotInitialized` outcome (set
            // `spec.create.enabled: true`) instead of a misleading "backend
            // unreachable, retry".
            || s.contains("not initialized")
        {
            KopiaErrorClass::NotFound
        } else if s.contains("error connecting to repository")
            || s.contains("unable to open repository")
            // kopia's other open-failure phrasing, and the index/blob download
            // failures behind it: a remote backend dropping connections while
            // the index loads (issue #477). AFTER the AuthFailure/NotFound arms,
            // so a failed open with a specific cause (bad password, not
            // initialized) keeps its specific class.
            || s.contains("failed to open repository")
            || s.contains("error loading indexes")
            || s.contains("unexpected eof")
            || s.contains("connection refused")
            || s.contains("dial tcp")
            || s.contains("no route to host")
            || s.contains("timeout")
            // `kopia repository connect`'s wrapper for a backend it could not
            // reach (`can't connect to storage: error retrieving storage
            // config …`), and the connection drops behind it: an S3 endpoint
            // closing or resetting the connection mid-request (issue #830).
            // Without these the connect path's phrasing fell through to
            // `Unknown`, which parks a once-`Ready` repository at terminal
            // `Failed` instead of `Degraded`. AFTER the AuthFailure through
            // NotFound arms, so a connect failure with a specific cause
            // (`… Access Denied`, a missing path) keeps its specific class.
            || s.contains("can't connect to storage")
            || s.contains("connection closed")
            || s.contains("connection reset")
            || s.contains("broken pipe")
            // DNS resolution failure (Go's net resolver: `lookup <host> …: no
            // such host`). Deliberately AFTER the NotFound arm above: none of
            // its substrings ("no such file or directory", "not found", …)
            // match this phrasing, and keeping it here means it can never
            // shadow a genuine missing-path classification.
            || s.contains("no such host")
            // TLS / certificate failures reaching the backend (Go: `tls: …`,
            // `x509: certificate signed by unknown authority`, `certificate
            // has expired`). The endpoint is unreachable-as-configured — the
            // fix is the endpoint/CA/trust config, and the repository gate
            // should engage. AFTER the AuthFailure/AccessDenied arms above so
            // "certificate" can never capture a credential/authorization
            // message (those arms match their own specific phrasings first).
            || s.contains("tls:")
            || s.contains("x509")
            || s.contains("certificate")
        {
            KopiaErrorClass::RepositoryUnavailable
        } else if s.contains("upload error") || s.contains("failed to prepare source") {
            KopiaErrorClass::SourceError
        } else {
            KopiaErrorClass::Unknown
        }
    }
}

/// Whether a [`KopiaErrorClass::NotFound`] connect failure is the backend
/// reporting a *genuinely uninitialized* repository (kopia's
/// `ErrRepositoryNotInitialized`: "repository not initialized in the provided
/// storage") rather than a *missing path / mount* ("no such file or directory",
/// "does not exist").
///
/// Both phrasings classify as [`KopiaErrorClass::NotFound`] (so first-bootstrap
/// `create` still fires for either), but they mean very different things for an
/// already-`Ready` repository under the health probe:
///
/// * genuine "not initialized" ⇒ the backend answered and the kopia format blob
///   is gone — a candidate *vanished repository* (`RepositoryVanished`).
/// * a missing path / mount ⇒ the PVC isn't bound or the export moved — a
///   *backend/mount fault* (`BackendReachable=False`), NOT a wipe. Recreating
///   here would be catastrophic, so the two must never be conflated.
///
/// Returns `false` for any non-`NotFound` stderr; callers gate on the class first.
///
/// ```
/// use kopiur_kopia::notfound_is_uninitialized;
/// assert!(notfound_is_uninitialized("repository not initialized in the provided storage"));
/// assert!(!notfound_is_uninitialized("open /repo/kopia.repository: no such file or directory"));
/// ```
pub fn notfound_is_uninitialized(stderr: &str) -> bool {
    stderr.to_ascii_lowercase().contains("not initialized")
}

/// Whether a **successful** (exit 0) `snapshot create` that produced no JSON on
/// stdout was kopia deliberately declining to write a manifest because the
/// source is byte-identical to the previous snapshot.
///
/// kopia's message is:
///
/// ```text
///  Not saving snapshot because no files have been changed since previous snapshot
/// ```
///
/// This is gated by the **retention**-policy knob `ignoreIdenticalSnapshots`
/// (`*OptionalBool`, kopia default `false`). With it on, `snapshot create
/// --json` exits 0, writes **nothing** to stdout, and says why only on stderr —
/// which read as a hard `EmptyOutput` failure and terminally failed the
/// `Snapshot` CR (#351).
///
/// Matched on the stable middle of the sentence rather than the whole string:
/// kopia prefixes it with a leading space and has reworded the surrounding
/// phrasing across releases, but "no files have been changed" has been
/// constant. Case-insensitive for the same reason.
///
/// ```
/// use kopiur_kopia::snapshot_skipped_unchanged;
/// assert!(snapshot_skipped_unchanged(
///     " Not saving snapshot because no files have been changed since previous snapshot"
/// ));
/// assert!(!snapshot_skipped_unchanged("Snapshotting app@host:/pvc/data ..."));
/// assert!(!snapshot_skipped_unchanged(""));
/// ```
pub fn snapshot_skipped_unchanged(stderr: &str) -> bool {
    stderr
        .to_ascii_lowercase()
        .contains("no files have been changed")
}

impl fmt::Display for KopiaErrorClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
