//! Translating ReplicationSources: each into a policy/schedule group, deriving
//! (once per Secret) the Repository it points at.

// The pure translation core lives in the `kopiur-migrate` crate; the bare
// `kopia::`/`translate::`/`volsync_types::` paths in this file resolve
// through these imports.
use kopiur_migrate::{kopia, translate, volsync_types};

use super::io::RawVolsync;
use super::{
    Migration, MoverKind, RepoInputs, RepoKey, Translated, any_unmappable_note,
    check_cross_mover_collision, emit_kopia_repository_objects, emit_repository_objects,
    explicit_repo_ref, group_push, repository_field,
};
use crate::error::CliError;
use translate::Translation;
use volsync_types::{MoverBlock, ReplicationSourceSpec};

/// Decode a ReplicationSource's spec, naming the object on failure.
fn decode_source_spec(source: &RawVolsync) -> Result<ReplicationSourceSpec, CliError> {
    let (ns, name) = (&source.namespace, &source.name);
    serde_json::from_value(source.spec.clone()).map_err(|e| CliError::MigrationInput {
        what: format!("ReplicationSource {ns}/{name}: cannot decode spec: {e}"),
        fix: "check the object; only volsync.backube/v1alpha1 shapes are supported".into(),
    })
}

/// Translate one ReplicationSource's spec with its mover's translator.
fn translate_source(
    mover: &MoverBlock<'_>,
    name: &str,
    ns: &str,
    spec: &ReplicationSourceSpec,
    repo_ref: &serde_json::Value,
) -> Result<Translation, CliError> {
    match mover {
        MoverBlock::Restic(_) => {
            translate::translate_source(name, ns, spec, repo_ref).map_err(|what| {
                CliError::MigrationInput {
                    what,
                    fix: "only restic-mover ReplicationSources are translatable".into(),
                }
            })
        }
        MoverBlock::Kopia(_) => kopia::translate_source(name, ns, spec, repo_ref).map_err(|what| {
            CliError::MigrationInput {
                what,
                fix: "check the ReplicationSource's spec.kopia block".into(),
            }
        }),
    }
}

impl Migration {
    /// Translate one ReplicationSource into its policy/schedule group,
    /// deriving (once per Secret) the Repository it points at.
    pub(super) async fn add_source(
        &mut self,
        source: &RawVolsync,
        inputs: &RepoInputs<'_>,
    ) -> Result<(), CliError> {
        let name = source.name.clone();
        let ns = source.namespace.clone();
        let spec = decode_source_spec(source)?;

        let mover = spec.mover().map_err(|what| CliError::MigrationInput {
            what: format!("ReplicationSource {ns}/{name} {what}"),
            fix: "only restic- and (fork) kopia-mover ReplicationSources are translatable".into(),
        })?;
        let (mover_kind, secret_name) = match &mover {
            MoverBlock::Restic(r) => (MoverKind::Restic, r.repository.clone().unwrap_or_default()),
            MoverBlock::Kopia(k) => (MoverKind::Kopia, k.repository.clone().unwrap_or_default()),
        };
        // Empty mover repository under --resolve-secrets would later try to GET a
        // Secret with an empty name; name the offending source instead.
        if inputs.args.repository.is_none() && secret_name.is_empty() {
            let field = repository_field(mover_kind);
            return Err(CliError::MigrationInput {
                what: format!(
                    "ReplicationSource {ns}/{name} has no {field}, which --resolve-secrets needs"
                ),
                fix: "set it to the repository Secret name, or pass --repository".into(),
            });
        }
        self.saw(mover_kind);

        // Which kopiur repository the policy points at.
        let repo_ref = match &inputs.args.repository {
            Some(existing) => explicit_repo_ref(inputs.args, existing),
            // --resolve-secrets: derive (and emit, once per Secret).
            None => {
                self.source_repo_ref(&mover, mover_kind, &ns, &name, &secret_name, inputs)
                    .await?
            }
        };

        let translation = translate_source(&mover, &name, &ns, &spec, &repo_ref)?;
        // Held until every source is translated: `finish_sources` may merge a
        // scheduled + manual pair on one PVC into one policy (#871).
        self.pending_sources.push(translate::SourceUnit {
            name,
            namespace: ns,
            key: (mover_kind, secret_name),
            translation,
        });
        Ok(())
    }

    /// After every [`Self::add_source`]: merge VolSync's scheduled + manual
    /// ReplicationSource pairs per PVC ([`translate::merge_manual_companions`]),
    /// then group the objects per source and record each emitted policy for
    /// destination pairing. A merged-away manual source keeps its accounting
    /// (where its token went) but contributes no objects and no policy.
    pub(super) fn finish_sources(&mut self) {
        let mut units = std::mem::take(&mut self.pending_sources);
        translate::merge_manual_companions(&mut units);
        for unit in units {
            let translate::SourceUnit {
                name,
                namespace,
                key: (mover_kind, secret_name),
                translation,
            } = unit;
            if !translation.objects.is_empty() {
                group_push(
                    &mut self.groups,
                    &name,
                    mover_kind,
                    translation.objects.iter().cloned(),
                );
                self.policies_by_secret
                    .entry((mover_kind, namespace, secret_name))
                    .or_default()
                    .push(name.clone());
            }
            self.translated.push(Translated {
                source: format!("replicationsource/{name}"),
                translation,
            });
        }
    }

    /// The Repository a source's policy points at under `--resolve-secrets`:
    /// the one already derived from this Secret, else derived (and emitted) now.
    async fn source_repo_ref(
        &mut self,
        mover: &MoverBlock<'_>,
        mover_kind: MoverKind,
        ns: &str,
        name: &str,
        secret_name: &str,
        inputs: &RepoInputs<'_>,
    ) -> Result<serde_json::Value, CliError> {
        let key: RepoKey = (mover_kind, ns.to_string(), secret_name.to_string());
        if let Some(r) = self.emitted_repos.get(&key) {
            return Ok(r.clone());
        }
        check_cross_mover_collision(&self.emitted_repos, mover_kind, ns, secret_name)?;
        let secret =
            inputs
                .secrets
                .get(ns, secret_name)
                .await?
                .ok_or_else(|| CliError::MigrationInput {
                    what: format!(
                        "ReplicationSource {ns}/{name} references repository Secret \
                     {secret_name:?}, which does not exist"
                    ),
                    fix: if inputs.offline && !inputs.args.from_cluster_secrets {
                        "supply it via --secrets, or pass --repository to skip secret \
                     resolution"
                            .into()
                    } else {
                        "fix the VolSync object or pass --repository to skip secret \
                     resolution"
                            .into()
                    },
                })?;
        let (emitted, has_unmappable) = match mover {
            MoverBlock::Restic(_) => {
                let emitted = emit_repository_objects(ns, secret_name, &secret)?;
                self.shared_restic = true;
                (emitted, true) // the password placeholder
            }
            MoverBlock::Kopia(k) => {
                let emitted = emit_kopia_repository_objects(
                    ns,
                    secret_name,
                    &secret,
                    k.mover_volumes.as_deref(),
                )?;
                self.shared_kopia = true;
                let unmappable = any_unmappable_note(&emitted.2);
                (emitted, unmappable)
            }
        };
        Ok(self.record_repository(key, secret_name, emitted, has_unmappable))
    }
}
