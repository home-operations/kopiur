//! Repository credential Secrets for mover Jobs: the missing-credentials
//! check, the stable per-CR projected copies ([`projected`]), their reaping
//! ([`reap`]), and resolving/projecting what a Job loads ([`resolve`]).

use k8s_openapi::api::core::v1::Secret;
use kube::Api;

use crate::error::{Error, Result};

mod projected;
mod reap;
mod resolve;

pub use projected::*;
pub(crate) use reap::*;
pub use resolve::*;

/// Context for the missing-credentials message: which Secrets the mover Job needs
/// in its namespace, and where the referencing repository keeps them (so the
/// message can name the cross-namespace mismatch).
pub struct CredsContext<'a> {
    /// Secret names the mover Job loads via `envFrom`, required in the Job's ns.
    pub secret_names: &'a [String],
    /// `Repository` or `ClusterRepository` — the kind of the referencing repo.
    pub repo_kind: &'a str,
    /// Name of the referencing repository.
    pub repo_name: &'a str,
    /// Namespace the repository's credential Secret lives in, when explicit (a
    /// `ClusterRepository` pins it, e.g. `kopiur-system`). `None` ⇒ same-namespace
    /// reference (a namespaced `Repository`).
    pub repo_secret_namespace: Option<&'a str>,
}

/// The actionable message for a credentials Secret missing from the mover Job's
/// namespace (ADR §4.12; the project's what/why/how-to-fix rule). Pure so the
/// exact text is unit-asserted. Names the missing Secret and namespace, explains
/// why (the mover loads it via namespace-local `envFrom`), states where the repo
/// currently keeps it, and gives concrete fixes.
pub fn missing_creds_message(secret: &str, job_ns: &str, ctx: &CredsContext) -> String {
    let mut msg = format!(
        "credentials Secret `{secret}` does not exist in namespace `{job_ns}`, where the mover \
         Job runs (envFrom cannot read a Secret from another namespace)."
    );
    match ctx.repo_secret_namespace {
        // Cross-namespace mismatch (typically a ClusterRepository whose Secret is
        // pinned to the operator namespace): name both ends and offer both fixes.
        Some(src) if src != job_ns => {
            msg.push_str(&format!(
                " The {kind} `{name}` keeps that Secret in namespace `{src}`. Fix: create a \
                 Secret `{secret}` in `{job_ns}` with the same keys (e.g. `KOPIA_PASSWORD` and \
                 backend keys), or use a namespaced Repository in `{job_ns}`.",
                kind = ctx.repo_kind,
                name = ctx.repo_name,
            ));
        }
        // Same-namespace reference: the Secret simply isn't there yet.
        _ => {
            msg.push_str(&format!(
                " Fix: create a Secret `{secret}` in `{job_ns}` for {kind} `{name}` with the \
                 repository credentials (e.g. `KOPIA_PASSWORD` and any backend keys).",
                kind = ctx.repo_kind,
                name = ctx.repo_name,
            ));
        }
    }
    msg
}

/// The actionable message for the first credential Secret missing from the mover
/// Job's namespace, or `None` if all are present. Lets a caller surface the
/// blocking condition + Event before requeueing (see [`crate::io::publish_missing_creds_event`]).
pub async fn first_missing_cred(
    client: &kube::Client,
    job_ns: &str,
    ctx: &CredsContext<'_>,
) -> Result<Option<String>> {
    let api: Api<Secret> = Api::namespaced(client.clone(), job_ns);
    for name in ctx.secret_names {
        if api.get_opt(name).await?.is_none() {
            return Ok(Some(missing_creds_message(name, job_ns, ctx)));
        }
    }
    Ok(None)
}

/// Verify every credential Secret the mover Job needs exists in its namespace,
/// before launching a Job that would otherwise hang on a missing-Secret `envFrom`.
/// Returns an actionable [`Error::MissingDependency`] (Transient — a GitOps apply
/// may add the Secret shortly) naming the first missing Secret. Used by the
/// bootstrap paths (repository/cluster-repository), whose Secret is same-namespace;
/// the Snapshot/Restore paths use [`first_missing_cred`] to also surface a condition.
pub async fn ensure_creds_present(
    client: &kube::Client,
    job_ns: &str,
    ctx: &CredsContext<'_>,
) -> Result<()> {
    match first_missing_cred(client, job_ns, ctx).await? {
        Some(msg) => Err(Error::MissingDependency(msg)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests;
