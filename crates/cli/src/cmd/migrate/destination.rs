//! Translating ReplicationDestinations (opt-in): each into a Restore, paired
//! with a source policy via the shared Secret.

// The pure translation core lives in the `kopiur-migrate` crate. The bare
// `kopia::`/`translate::`/`volsync_types::` paths used throughout this file
// resolve through these aliases, so the call sites stay byte-identical.
use kopiur_migrate::{kopia, translate, volsync_types};

use super::io::RawVolsync;
use super::{
    Migration, MoverKind, RepoInputs, RepoKey, Translated, any_unmappable_note,
    check_cross_mover_collision, emit_kopia_repository_objects, explicit_repo_ref, group_push,
    has_placeholder, repository_field,
};
use crate::error::CliError;
use translate::{FieldNote, Translation};
use volsync_types::{DestMoverBlock, ReplicationDestinationSpec};

/// The `fromPolicy.name` placeholder a destination gets when its Secret does
/// not pair with exactly one translated source policy.
const UNPAIRED_POLICY: &str = "REPLACE_ME-policy";

/// Decode a ReplicationDestination's spec, naming the object on failure.
fn decode_destination_spec(dest: &RawVolsync) -> Result<ReplicationDestinationSpec, CliError> {
    let (ns, name) = (&dest.namespace, &dest.name);
    serde_json::from_value(dest.spec.clone()).map_err(|e| CliError::MigrationInput {
        what: format!("ReplicationDestination {ns}/{name}: cannot decode spec: {e}"),
        fix: "check the object".into(),
    })
}

/// The fromPolicy fallback used the placeholder: surface it as unmappable.
fn flag_unpaired_policy(translation: &mut Translation, mover_kind: MoverKind, dest_secret: &str) {
    translation.has_unmappable = true;
    translation.notes.push(FieldNote {
        field: repository_field(mover_kind).into(),
        disposition: translate::Disposition::Unmappable {
            reason: format!(
                "could not match Secret {dest_secret:?} to exactly one translated \
                 policy; set fromPolicy.name before applying"
            ),
        },
    });
}

impl Migration {
    /// The source policy a destination pairs with via the shared Secret (the
    /// fromPolicy fallback; a kopia destination with an explicit identity does
    /// not use it), or [`UNPAIRED_POLICY`] unless exactly one matches.
    fn paired_policy(&self, mover_kind: MoverKind, ns: &str, dest_secret: &str) -> String {
        match self
            .policies_by_secret
            .get(&(mover_kind, ns.to_string(), dest_secret.to_string()))
            .map(Vec::as_slice)
        {
            Some([only]) => only.clone(),
            _ => UNPAIRED_POLICY.to_string(),
        }
    }

    /// Translate one ReplicationDestination into a Restore, grouped with its
    /// paired source's file (or its own file when unpaired).
    pub(super) async fn add_destination(
        &mut self,
        dest: &RawVolsync,
        inputs: &RepoInputs<'_>,
    ) -> Result<(), CliError> {
        let name = dest.name.clone();
        let ns = dest.namespace.clone();
        let spec = decode_destination_spec(dest)?;
        let mover = spec.mover().map_err(|what| CliError::MigrationInput {
            what: format!("ReplicationDestination {ns}/{name} {what}"),
            fix: "only restic- and (fork) kopia-mover ReplicationDestinations are translatable"
                .into(),
        })?;
        let (mover_kind, dest_secret) = match &mover {
            DestMoverBlock::Restic(r) => {
                (MoverKind::Restic, r.repository.clone().unwrap_or_default())
            }
            DestMoverBlock::Kopia(k) => {
                (MoverKind::Kopia, k.repository.clone().unwrap_or_default())
            }
        };
        self.saw(mover_kind);
        let policy = self.paired_policy(mover_kind, &ns, &dest_secret);
        let mut translation = match &mover {
            DestMoverBlock::Restic(_) => {
                translate::translate_destination(&name, &ns, &spec, &policy).map_err(|what| {
                    CliError::MigrationInput {
                        what,
                        fix: "only restic-mover ReplicationDestinations are translatable".into(),
                    }
                })?
            }
            DestMoverBlock::Kopia(k) => {
                // An identity-source Restore needs spec.repository; resolve it
                // the same way sources do (emitting the Repository when this
                // Secret was not seen via a source).
                let repo_ref = match &inputs.args.repository {
                    Some(existing) => explicit_repo_ref(inputs.args, existing),
                    None => {
                        self.destination_repo_ref(
                            k.mover_volumes.as_deref(),
                            &ns,
                            &name,
                            &dest_secret,
                            inputs,
                        )
                        .await?
                    }
                };
                kopia::translate_destination(&name, &ns, &spec, &repo_ref, &policy).map_err(
                    |what| CliError::MigrationInput {
                        what,
                        fix: "check the ReplicationDestination's spec.kopia block".into(),
                    },
                )?
            }
        };
        // The fromPolicy fallback may have used the placeholder; surface it.
        if policy == UNPAIRED_POLICY && has_placeholder(&translation.objects) {
            flag_unpaired_policy(&mut translation, mover_kind, &dest_secret);
        }
        // Group the Restore with its paired source's file, or its own file when
        // unpaired.
        let group_name = if policy == UNPAIRED_POLICY {
            format!("destination-{name}")
        } else {
            policy.clone()
        };
        group_push(
            &mut self.groups,
            &group_name,
            mover_kind,
            translation.objects.iter().cloned(),
        );
        self.translated.push(Translated {
            source: format!("replicationdestination/{name}"),
            translation,
        });
        Ok(())
    }

    /// The Repository a kopia destination's identity-source Restore points at
    /// under `--resolve-secrets`: the one already derived from this Secret,
    /// else derived (and emitted) now.
    async fn destination_repo_ref(
        &mut self,
        mover_volumes: Option<&[volsync_types::MoverVolume]>,
        ns: &str,
        name: &str,
        dest_secret: &str,
        inputs: &RepoInputs<'_>,
    ) -> Result<serde_json::Value, CliError> {
        if dest_secret.is_empty() {
            return Err(CliError::MigrationInput {
                what: format!(
                    "ReplicationDestination {ns}/{name} has no \
                     spec.kopia.repository, which --resolve-secrets needs"
                ),
                fix: "set spec.kopia.repository, or pass --repository".into(),
            });
        }
        let key: RepoKey = (MoverKind::Kopia, ns.to_string(), dest_secret.to_string());
        if let Some(r) = self.emitted_repos.get(&key) {
            return Ok(r.clone());
        }
        check_cross_mover_collision(&self.emitted_repos, MoverKind::Kopia, ns, dest_secret)?;
        let secret =
            inputs
                .secrets
                .get(ns, dest_secret)
                .await?
                .ok_or_else(|| CliError::MigrationInput {
                    what: format!(
                        "ReplicationDestination {ns}/{name} references repository \
                     Secret {dest_secret:?}, which does not exist"
                    ),
                    fix: "fix the VolSync object or pass --repository".into(),
                })?;
        let emitted = emit_kopia_repository_objects(ns, dest_secret, &secret, mover_volumes)?;
        self.shared_kopia = true;
        let has_unmappable = any_unmappable_note(&emitted.2);
        Ok(self.record_repository(key, dest_secret, emitted, has_unmappable))
    }
}
