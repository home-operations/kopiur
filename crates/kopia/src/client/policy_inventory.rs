//! Whole-repository policy verbs: list every policy, move policies between
//! repositories (export/import), and set one policy on many targets at once.

use std::collections::BTreeMap;

use tokio::io::AsyncWriteExt;

use super::PolicyArgs;
use super::arg::{display_args, plain};
use super::connected::{ReadSession, Route, WriteSession};
use super::policy::policy_set_many_args;
use super::stdin::StdinOutcome;
use crate::error::KopiaError;
use crate::model::PolicyEntry;

/// Most targets one `policy set` names, keeping the argv far below any limit.
const POLICY_SET_CHUNK: usize = 500;

impl<R: Route> ReadSession<R> {
    /// Every policy DEFINED in the repository (`kopia policy list --json`), the
    /// global one included. A target with no policy of its own is not listed.
    pub async fn policy_list(&self) -> Result<Vec<PolicyEntry>, KopiaError> {
        let args = ["policy", "list", "--json"].map(String::from);
        self.runner().run_json(&args, "policy list").await
    }

    /// Every defined policy in full (`kopia policy export`), keyed by target
    /// (`(global)`, `@host`, `user@host`, `user@host:/path`). The bodies stay
    /// opaque JSON: they are only ever handed to [`WriteSession::policy_import`].
    pub async fn policy_export(&self) -> Result<BTreeMap<String, serde_json::Value>, KopiaError> {
        let args = ["policy", "export"].map(String::from);
        self.runner().run_json(&args, "policy export").await
    }
}

impl<R: Route> WriteSession<R> {
    /// Set `policy` on every one of `targets`, opening the repository once per
    /// [`POLICY_SET_CHUNK`]. Like [`Self::policy_set`] it merges: flags `policy`
    /// leaves out keep their stored value. No targets is a no-op.
    pub async fn policy_set_many(
        &self,
        targets: impl IntoIterator<Item = &String>,
        policy: &PolicyArgs,
    ) -> Result<(), KopiaError> {
        let targets: Vec<String> = targets.into_iter().cloned().collect();
        for chunk in targets.chunks(POLICY_SET_CHUNK) {
            self.runner()
                .run_ok(&policy_set_many_args(chunk, policy))
                .await?;
        }
        Ok(())
    }

    /// Store `policies` (the shape [`ReadSession::policy_export`] returns), replacing
    /// each target's policy and leaving other targets alone. No policies is a
    /// no-op.
    pub async fn policy_import(
        &self,
        policies: &BTreeMap<String, serde_json::Value>,
    ) -> Result<(), KopiaError> {
        if policies.is_empty() {
            return Ok(());
        }
        let body = serde_json::to_vec(policies).map_err(|source| KopiaError::Json {
            context: "policy import".to_string(),
            source,
        })?;
        let args = plain(&["policy", "import"].map(String::from));
        let runner = self.runner();
        let out = runner
            .run_with_stdin(&args, None, async |stdin| {
                // The runner bounds kopia only after this returns, and a body
                // larger than the pipe buffer waits for kopia to read it, which
                // it does not do until the repository is open.
                let budget = runner
                    .default_timeout
                    .unwrap_or(super::DEFAULT_STDIN_FINALIZE_TIMEOUT);
                match tokio::time::timeout(budget, stdin.write_all(&body)).await {
                    // A write error means kopia exited before reading it all, so
                    // its own exit code and stderr are the diagnosis, not the
                    // broken pipe.
                    Ok(Ok(()) | Err(_)) => {}
                    Err(_) => {
                        return Err(KopiaError::Timeout {
                            args: display_args(&args),
                            seconds: budget.as_secs(),
                        });
                    }
                }
                Ok(StdinOutcome::Commit {
                    bytes: body.len() as u64,
                })
            })
            .await?;
        if out.code == Some(0) {
            Ok(())
        } else {
            Err(runner.non_zero_exit(&args, out.code, &out.stderr))
        }
    }
}
