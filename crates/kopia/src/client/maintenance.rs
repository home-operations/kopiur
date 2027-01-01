//! Maintenance verbs: info, index-blob count, ownership, client identity and
//! `maintenance run`.

use super::{DirectClient, DirectReadClient};
use crate::error::KopiaError;
use crate::model::{IndexBlobEntry, MaintenanceInfo};

/// Which maintenance pass to run.
///
/// `Serialize`/`Deserialize` so the mover work-spec can carry the mode as one
/// shared type (no parallel enum in `kopiur-mover`). Wire form is the camelCase
/// variant name (`"quick"` / `"full"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MaintenanceMode {
    /// `kopia maintenance run --no-full` — index compaction, epoch advance.
    Quick,
    /// `kopia maintenance run --full` — content GC + rewrite.
    Full,
}

impl DirectReadClient {
    /// Get maintenance info (`kopia maintenance info --json`).
    pub async fn maintenance_info(&self) -> Result<MaintenanceInfo, KopiaError> {
        let args = vec!["maintenance".into(), "info".into(), "--json".into()];
        self.runner().run_json(&args, "maintenance info").await
    }

    /// Count the repository's content-index blobs (`kopia index list --json`,
    /// array length). kopia's index is compacted by periodic maintenance; when
    /// maintenance stops (e.g. a stale lease owner), this grows unbounded and
    /// kopia eventually warns "Found too many index blobs (N), ensure periodic
    /// repository maintenance". The operator surfaces a Kubernetes Warning when
    /// this crosses a configurable threshold. Cheap — lists index-blob metadata
    /// only, no content read. Verified against kopia 0.23 (`index list
    /// --[no-]json`).
    pub async fn index_blob_count(&self) -> Result<i64, KopiaError> {
        let args = vec!["index".into(), "list".into(), "--json".into()];
        let entries: Vec<IndexBlobEntry> = self.runner().run_json(&args, "index list").await?;
        Ok(entries.len() as i64)
    }
}

impl DirectClient {
    /// Claim the repository's maintenance ownership for the *currently connected*
    /// identity (`kopia maintenance set --owner me`). kopia ties "who may run
    /// maintenance" to the connected user@hostname and rejects a `maintenance run`
    /// from anyone but the designated owner ("maintenance must be run by designated
    /// user: …"). A repo bootstrapped by the controller in-process is owned by the
    /// controller's identity, so a mover Job (a different pod) MUST claim ownership
    /// before it can run maintenance. Idempotent; no JSON, success is exit 0.
    pub async fn maintenance_set_owner_me(&self) -> Result<(), KopiaError> {
        let args = vec![
            "maintenance".into(),
            "set".into(),
            "--owner".into(),
            "me".into(),
        ];
        self.runner().run_ok(&args).await.map(|_| ())
    }

    /// Set the repository's maintenance owner to an EXPLICIT `user@hostname`
    /// (`kopia maintenance set --owner <owner>`). Used by the bootstrap mover
    /// right after `repository create` to stamp the stable, lease-derived
    /// owner (`kopiur_api::maintenance::kopia_owner_for_lease`) instead of the
    /// creating pod's ephemeral identity — without this, every later
    /// maintenance mover sees a foreign owner and `takeoverPolicy: Never`
    /// yields forever. Verified against kopia 0.23 `maintenance set --help`
    /// (`--owner=OWNER  Set maintenance owner user@hostname`).
    pub async fn maintenance_set_owner(&self, owner: &str) -> Result<(), KopiaError> {
        let args = vec![
            "maintenance".into(),
            "set".into(),
            "--owner".into(),
            owner.into(),
        ];
        self.runner().run_ok(&args).await.map(|_| ())
    }

    /// Switch the CONNECTED client identity (`kopia repository set-client
    /// --username … --hostname …`). The maintenance mover assumes the stable
    /// lease-derived identity this way (kopia 0.23 has no identity override on
    /// `repository connect`; the OS user@pod-hostname is ephemeral), so
    /// `maintenance set --owner me` records a stable string and the
    /// designated-user check passes on every later run. Verified against
    /// kopia 0.23 `repository set-client --help`.
    pub async fn repository_set_client_identity(
        &self,
        username: &str,
        hostname: &str,
    ) -> Result<(), KopiaError> {
        let args = vec![
            "repository".into(),
            "set-client".into(),
            format!("--username={username}"),
            format!("--hostname={hostname}"),
        ];
        self.runner().run_ok(&args).await.map(|_| ())
    }

    /// Run a maintenance pass. kopia's `maintenance run` does not emit JSON;
    /// success is exit code 0. The caller must already be the designated
    /// maintenance owner (see [`maintenance_set_owner_me`](Self::maintenance_set_owner_me)).
    pub async fn maintenance_run(&self, mode: MaintenanceMode) -> Result<(), KopiaError> {
        let mut args = vec!["maintenance".into(), "run".into()];
        match mode {
            MaintenanceMode::Quick => args.push("--no-full".into()),
            MaintenanceMode::Full => args.push("--full".into()),
        }
        self.runner().run_ok(&args).await.map(|_| ())
    }
}
