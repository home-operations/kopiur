//! Credential Secrets, their keys, and the kopia passwords the scenarios use.

// --- Secrets -------------------------------------------------------------------
/// Filesystem-backend credentials (just `KOPIA_PASSWORD`).
pub const SECRET_FS_CREDS: &str = "kopia-creds";
/// S3-backend credentials: repo password + AWS keys in one Secret (the homelab
/// single-secret layout the mover dedupes to one `envFrom`).
pub const SECRET_S3_CREDS: &str = "kopia-s3-creds";
/// Valid S3 keys but a WRONG repo password — exercises the safe-create guard.
pub const SECRET_S3_BADPW: &str = "kopia-s3-badpw";

// --- Split-secret layout (#416) --------------------------------------------------
// The password and the backend keys live in SEPARATE Secrets, so any pod that
// env-injects only one of them fails to connect. The single-Secret fixture above
// dedupes to one `envFrom` and therefore HID the class of bug where the second
// Secret is dropped (the kopia UI server crashlooped exactly this way).
/// AWS keys ONLY (no repo password) — pair with [`SECRET_KOPIA_PW_ONLY`].
pub const SECRET_S3_KEYS_ONLY: &str = "kopia-s3-keys-only";
/// Repo password ONLY (no backend keys) — pair with [`SECRET_S3_KEYS_ONLY`].
pub const SECRET_KOPIA_PW_ONLY: &str = "kopia-password-only";

// --- S3→S3 replication isolation (crates/e2e/tests/replication/, #200) ---------
// Two DISJOINT, bucket-scoped MinIO users so a replication mover proves it uses the
// DESTINATION's credentials (not the source's) for `sync-to`: the source user cannot
// write the destination bucket, so if the KOPIUR_DEST_ remap were broken the sync-to
// write would be denied and the run would never succeed.
/// Repo password + the source-scoped S3 keys.
pub const SECRET_S3_REPL_SRC: &str = "kopia-s3-repl-src";
/// Repo password + the destination-scoped S3 keys.
pub const SECRET_S3_REPL_DST: &str = "kopia-s3-repl-dst";
/// Access key of the MinIO user allowed to write ONLY the source bucket.
pub const S3_REPL_SRC_KEY: &str = "replsrcuser";
/// Secret key of the source-scoped MinIO user (MinIO requires ≥8 chars).
pub const S3_REPL_SRC_SECRET: &str = "replsrcsecret123";
/// Access key of the MinIO user allowed to write ONLY the destination bucket.
pub const S3_REPL_DST_KEY: &str = "repldstuser";
/// Secret key of the destination-scoped MinIO user.
pub const S3_REPL_DST_SECRET: &str = "repldstsecret123";
/// Source bucket for the #677 apply-order scenario (a `ClusterRepository` created
/// after the `RepositoryReplication` that references it).
pub const BUCKET_REPL_APPLY_ORDER_SRC: &str = "kopiur-repl-677-src";
/// Destination bucket for the #677 apply-order scenario.
pub const BUCKET_REPL_APPLY_ORDER_DST: &str = "kopiur-repl-677-dst";
/// Source bucket for the S3→S3 isolation scenario (writable only by [`S3_REPL_SRC_KEY`]).
pub const S3_REPL_SRC_BUCKET: &str = "kopiur-repl-s2s-src";
/// Destination bucket for the S3→S3 isolation scenario (writable only by [`S3_REPL_DST_KEY`]).
pub const S3_REPL_DST_BUCKET: &str = "kopiur-repl-s2s-dst";

/// The env key kopia/the mover read the repository password from.
pub const KEY_KOPIA_PASSWORD: &str = "KOPIA_PASSWORD";
/// AWS access-key env key (kopia 0.23 reads it from the environment).
pub const KEY_AWS_ACCESS_KEY_ID: &str = "AWS_ACCESS_KEY_ID";
/// AWS secret-key env key.
pub const KEY_AWS_SECRET_ACCESS_KEY: &str = "AWS_SECRET_ACCESS_KEY";

/// The correct e2e repo password.
pub const KOPIA_PASSWORD: &str = "e2e-test-password-123";
/// A deliberately wrong password for the safe-create guard scenario.
pub const KOPIA_BADPW: &str = "this-is-the-wrong-password";
