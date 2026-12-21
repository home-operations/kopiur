//! **Pure** reconcile decisions: desired-vs-observed placement
//! ([`plan_server`]) and where the server's repository credentials come from
//! ([`plan_server_creds`]).

/// The desired-vs-observed server reconcile decision. Owner-ref GC only fires on CR
/// deletion, so toggling the server off or moving its namespace needs an explicit
/// teardown — this pure function decides which, and the reconciler executes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerAction {
    /// Ensure the server exists in `namespace`.
    Ensure {
        /// The desired server namespace.
        namespace: String,
    },
    /// The desired namespace changed: create in `to`, delete the stale objects in `from`.
    Migrate {
        /// The stale (observed) namespace to tear down.
        from: String,
        /// The new (desired) namespace to ensure.
        to: String,
    },
    /// The server was removed/disabled: delete the objects in `namespace`.
    Teardown {
        /// The observed namespace whose objects to delete.
        namespace: String,
    },
    /// Nothing to do (no server desired, none observed).
    Noop,
}

/// Decide the server action from the desired namespace (`Some` when a server is
/// configured) and the last-applied namespace pinned in `status.server.namespace`.
pub fn plan_server(desired_ns: Option<&str>, observed_ns: Option<&str>) -> ServerAction {
    match (desired_ns, observed_ns) {
        (Some(d), None) => ServerAction::Ensure {
            namespace: d.to_string(),
        },
        (Some(d), Some(o)) if d == o => ServerAction::Ensure {
            namespace: d.to_string(),
        },
        (Some(d), Some(o)) => ServerAction::Migrate {
            from: o.to_string(),
            to: d.to_string(),
        },
        (None, Some(o)) => ServerAction::Teardown {
            namespace: o.to_string(),
        },
        (None, None) => ServerAction::Noop,
    }
}

/// The operator-owned mirror of a `ClusterRepository`'s `idx`-th credential Secret
/// (see [`kopiur_api::creds::mover_creds_secret_refs`] for the index order:
/// password first, backend auth second), placed in the server namespace (envFrom
/// needs a same-namespace Secret).
///
/// ON-CLUSTER NAME: idx 0 keeps the exact pre-#416 single-mirror name so every
/// deployed single-secret cluster server upgrades with an SSA no-op (no orphaned
/// copy, no pod roll); higher indices append `-{idx}`. Bounded to 63 characters
/// for an instance whose server could not have worked (#887; see
/// [`super::layout::server_child_name`]).
pub fn mirrored_creds_secret_name(instance: &str, idx: usize) -> String {
    use super::layout::{MIRRORED_CREDS_SUFFIX, server_child_name};
    match idx {
        0 => server_child_name(instance, MIRRORED_CREDS_SUFFIX),
        n => server_child_name(instance, &format!("{MIRRORED_CREDS_SUFFIX}-{n}")),
    }
}

/// How the server Deployment obtains one credential Secret for `envFrom`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerCredsSource {
    /// The Secret already lives in the server namespace: envFrom it by name.
    Direct {
        /// Name of the Secret in the server namespace.
        name: String,
    },
    /// Cross-namespace (`ClusterRepository` only): SSA-copy
    /// `{src_namespace}/{src_name}` into the server namespace as `mirror_name`,
    /// then envFrom the mirror.
    Mirrored {
        /// Namespace the source Secret is read from.
        src_namespace: String,
        /// Name of the source Secret.
        src_name: String,
        /// Deterministic per-index mirror name in the server namespace.
        mirror_name: String,
    },
}

impl ServerCredsSource {
    /// The Secret name the Deployment's `envFrom` references (the mirror for a
    /// cross-namespace source).
    pub fn env_from_name(&self) -> &str {
        match self {
            ServerCredsSource::Direct { name } => name,
            ServerCredsSource::Mirrored { mirror_name, .. } => mirror_name,
        }
    }
}

/// The full per-reconcile credential plan for the server Deployment: how each
/// distinct Secret reaches the pod, and which stale mirror slots to delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerCredsPlan {
    /// One entry per distinct credential Secret, password-first (envFrom order).
    pub sources: Vec<ServerCredsSource>,
    /// Mirror-slot names NOT used this round, deleted best-effort so a stale
    /// copy of live credentials never outlives a topology change (2→1 refs,
    /// cross-ns → same-ns move). Always empty for a namespaced `Repository`
    /// (mirrors never existed there). Never contains a name this round's
    /// `sources` reference — a user Secret that happens to share a mirror-slot
    /// name must not be reaped out from under the running server.
    pub reap: Vec<String>,
}

/// Plan how the server Deployment obtains its credential Secrets.
///
/// * Namespaced `Repository` (`is_cluster: false`): every ref is [`Direct`] — the
///   secrets are same-namespace by construction (movers likewise require same-ns
///   without projection). A namespaced repo whose ref pins a *foreign* namespace
///   plus `spec.server` remains unsupported, exactly as before #416.
/// * `ClusterRepository`: each ref's source namespace is the reference's explicit
///   `namespace`, else `operator_namespace` — the same rule the repository itself
///   uses (`cluster_secret_namespace`), so "absent" means ONE thing on a
///   ClusterRepository. Were this to default to the server namespace while the
///   repository defaulted to the operator's, a user following the documented
///   default (Secret in the operator namespace) would bootstrap fine and then get
///   a server pod wedged on a Secret that isn't in its namespace. The server
///   namespace remains the last resort. A source already in the server namespace
///   is [`Direct`]; anything else is [`Mirrored`] under its index's
///   [`mirrored_creds_secret_name`].
///
/// [`Direct`]: ServerCredsSource::Direct
/// [`Mirrored`]: ServerCredsSource::Mirrored
pub fn plan_server_creds(
    instance: &str,
    server_ns: &str,
    refs: &[kopiur_api::creds::CredsSecretRef],
    is_cluster: bool,
    operator_namespace: Option<&str>,
) -> ServerCredsPlan {
    let sources: Vec<ServerCredsSource> = refs
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            if !is_cluster {
                return ServerCredsSource::Direct {
                    name: r.name.clone(),
                };
            }
            let src_ns = r
                .namespace
                .as_deref()
                .or(operator_namespace)
                .unwrap_or(server_ns);
            if src_ns == server_ns {
                ServerCredsSource::Direct {
                    name: r.name.clone(),
                }
            } else {
                ServerCredsSource::Mirrored {
                    src_namespace: src_ns.to_string(),
                    src_name: r.name.clone(),
                    mirror_name: mirrored_creds_secret_name(instance, idx),
                }
            }
        })
        .collect();

    // Reap every mirror slot this round did not claim — except a name that
    // collides with a live envFrom source (deleting the user's actual Secret
    // every reconcile would break the repository; the collision guard is why
    // this is set arithmetic, not "slots beyond len()").
    let reap = if is_cluster {
        (0..=kopiur_api::creds::MAX_CREDS_IDX)
            .map(|idx| mirrored_creds_secret_name(instance, idx))
            .filter(|slot| !sources.iter().any(|s| s.env_from_name() == slot))
            .collect()
    } else {
        Vec::new()
    };

    ServerCredsPlan { sources, reap }
}
