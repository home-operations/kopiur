//! [`MissingSessionSecret`]: which kind of credential Secret a browse session
//! pod is stuck waiting for, so the error names the one fix that applies.

/// The kind of credential Secret a session pod cannot start without. A session
/// reads no Secrets itself (the console's ServiceAccount holds no `secrets`
/// verbs, by design), so a missing one is only learnt from the stuck pod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissingSessionSecret {
    /// The operator's copy (`{job}-creds-N`) of a Secret from another
    /// namespace: the operator writes it when the session starts.
    OperatorCopy,
    /// The repository references this Secret in the session's own namespace.
    InNamespace,
    /// The repository keeps this Secret elsewhere and nothing copies it, so the
    /// user is expected to have placed a same-named one in the session's
    /// namespace, as for backups of it.
    SelfManaged {
        /// Where the repository's original lives, when its reference pins one.
        source_namespace: Option<String>,
        /// Where the repository's movers run, which decides the fixes on
        /// offer: projection can copy the Secret for an `InNamespace`
        /// repository, and never does under `Central`.
        execution: kopiur_api::ExecutionMode,
    },
    /// This snapshot's run opted into projection, so it would have been given
    /// the operator's copy, but it joined a session another, not opted-in
    /// snapshot started, which loads the original's name from the namespace
    /// and so needs the user's own same-named Secret.
    JoinedSelfManaged {
        /// Where the repository's original lives.
        source_namespace: String,
    },
}

impl MissingSessionSecret {
    /// The fix for a session in `namespace` stuck on `secret`.
    pub fn fix(&self, secret: &str, namespace: &str) -> String {
        match self {
            MissingSessionSecret::OperatorCopy => {
                "the operator copies it in when a session starts; check that the chart \
                 enables features.credentialProjection.enabled and that the operator is \
                 running, then retry"
                    .to_string()
            }
            MissingSessionSecret::InNamespace => format!("create it in {namespace}, then retry"),
            MissingSessionSecret::SelfManaged {
                source_namespace,
                execution,
            } => {
                let keys = match source_namespace {
                    Some(src) => format!("the same keys as the one in namespace {src}"),
                    None => "the repository credentials".to_string(),
                };
                // Exhaustive: a new execution mode must say which fixes apply.
                match execution {
                    kopiur_api::ExecutionMode::InNamespace => format!(
                        "create Secret {secret:?} in namespace {namespace} with {keys} (backups \
                         in {namespace} load that Secret too), or set \
                         spec.credentialProjection.allowed: true on the ClusterRepository and \
                         spec.credentialProjection.enabled: true on the SnapshotPolicy so the \
                         operator copies it, and browse a snapshot taken after that; then retry"
                    ),
                    // Under Central the session runs in the operator namespace
                    // and nothing is ever copied there: creating the Secret is
                    // the only fix, and projection settings change nothing.
                    kopiur_api::ExecutionMode::Central => format!(
                        "create Secret {secret:?} in namespace {namespace}, the operator \
                         namespace, with {keys}. This repository runs its movers there \
                         (execution.mode: Central), where credentials are never copied, so \
                         credentialProjection does not apply; then retry"
                    ),
                }
            }
            MissingSessionSecret::JoinedSelfManaged { source_namespace } => format!(
                "this snapshot joined a session another snapshot started, which loads \
                 Secret {secret:?} from namespace {namespace} itself instead of the \
                 operator's copy. Create Secret {secret:?} in namespace {namespace} with the \
                 same keys as the one in namespace {source_namespace}, or end that session \
                 (`kubectl kopiur session end`, or stop it in the console) and retry, so a \
                 session with the operator's copy is started"
            ),
        }
    }
}
