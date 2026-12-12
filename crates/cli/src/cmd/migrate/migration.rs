//! The run's accumulator: translates each VolSync object, dedups the derived
//! repositories, pairs destinations with source policies, and groups the
//! output per source.

use std::collections::BTreeMap;

// The pure translation core lives in the `kopiur-migrate` crate; the bare
// `translate::` paths in this file resolve through this import.
use kopiur_migrate::translate;

use super::io::SecretSource;
use super::{compose_banner, render_notes, render_yaml};
use crate::cli::MigrateVolsyncArgs;
use crate::error::CliError;
use translate::{FieldNote, Translation};

/// Which mover a translated object came from. Drives banner selection and
/// keys the per-Secret repository dedup (a restic- and a kopia-derived
/// Repository must never silently collide).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum MoverKind {
    /// Upstream restic mover.
    Restic,
    /// Fork kopia mover.
    Kopia,
}

/// Dedup key for an emitted Repository: `(mover, namespace, Secret name)`. The
/// namespace matters offline, where one run can span several namespaces and the
/// same Secret name in two namespaces is two different repositories.
pub(super) type RepoKey = (MoverKind, String, String);

/// Translated objects attributed to one ReplicationSource (so `--out-dir` can
/// write one file per source). `restic`/`kopia` record which mover paragraphs
/// the file's banner needs.
pub(super) struct Group {
    pub(super) name: String,
    pub(super) objects: Vec<serde_json::Value>,
    pub(super) restic: bool,
    pub(super) kopia: bool,
}

/// Append `objects` to the group named `name` (creating it if new), recording
/// the mover so the per-file banner is accurate.
pub(super) fn group_push(
    groups: &mut Vec<Group>,
    name: &str,
    mover: MoverKind,
    objects: impl IntoIterator<Item = serde_json::Value>,
) {
    let group = match groups.iter_mut().find(|g| g.name == name) {
        Some(g) => g,
        None => {
            groups.push(Group {
                name: name.to_string(),
                objects: Vec::new(),
                restic: false,
                kopia: false,
            });
            groups.last_mut().expect("just pushed")
        }
    };
    match mover {
        MoverKind::Restic => group.restic = true,
        MoverKind::Kopia => group.kopia = true,
    }
    group.objects.extend(objects);
}

/// One translated VolSync object, for reporting.
pub(super) struct Translated {
    pub(super) source: String,
    pub(super) translation: Translation,
}

/// What resolving a repository Secret needs from the invocation.
pub(super) struct RepoInputs<'a> {
    /// The parsed `migrate volsync` flags.
    pub(super) args: &'a MigrateVolsyncArgs,
    /// Whether the VolSync objects came from files (`-f`) rather than the cluster.
    pub(super) offline: bool,
    /// Where repository Secrets are read from.
    pub(super) secrets: &'a SecretSource,
}

/// The run's accumulated output: shared (deduped) Repository/Secret objects
/// vs per-source policy/schedule groups, the per-object accounting, and which
/// movers were seen.
#[derive(Default)]
pub(super) struct Migration {
    /// Shared (deduped) Repository/Secret objects.
    pub(super) shared: Vec<serde_json::Value>,
    /// Whether a restic-derived Repository landed in `shared` (its banner).
    pub(super) shared_restic: bool,
    /// Whether a kopia-derived Repository landed in `shared` (its banner).
    pub(super) shared_kopia: bool,
    /// Translated sources awaiting the per-PVC merge (`finish_sources`).
    pub(super) pending_sources: Vec<translate::SourceUnit<(MoverKind, String)>>,
    /// Per-source policy/schedule (and paired Restore) objects.
    pub(super) groups: Vec<Group>,
    /// Every translated object, for the stderr accounting.
    pub(super) translated: Vec<Translated>,
    /// The Repository ref already emitted per (mover, namespace, Secret).
    pub(super) emitted_repos: BTreeMap<RepoKey, serde_json::Value>,
    /// policy names per (mover, namespace, Secret), for destination pairing.
    pub(super) policies_by_secret: BTreeMap<RepoKey, Vec<String>>,
    /// Whether any restic-mover object was seen.
    pub(super) saw_restic: bool,
    /// Whether any kopia-mover object was seen.
    pub(super) saw_kopia: bool,
}

/// The `spec.repository` ref for an explicit `--repository`.
pub(super) fn explicit_repo_ref(args: &MigrateVolsyncArgs, existing: &str) -> serde_json::Value {
    let kind: kopiur_api::common::RepositoryKind = args.repository_kind.into();
    serde_json::json!({ "kind": format!("{kind:?}"), "name": existing })
}

/// Does any accounting note mark a field unmappable? Pure.
pub(super) fn any_unmappable_note(notes: &[FieldNote]) -> bool {
    notes
        .iter()
        .any(|note| matches!(note.disposition, translate::Disposition::Unmappable { .. }))
}

/// The VolSync Secret field a mover's repository lives in, for messages.
pub(super) fn repository_field(mover_kind: MoverKind) -> &'static str {
    match mover_kind {
        MoverKind::Restic => "spec.restic.repository",
        MoverKind::Kopia => "spec.kopia.repository",
    }
}

impl Migration {
    /// Record that `mover` contributed an object.
    pub(super) fn saw(&mut self, mover: MoverKind) {
        match mover {
            MoverKind::Restic => self.saw_restic = true,
            MoverKind::Kopia => self.saw_kopia = true,
        }
    }

    /// Record a derived Repository (+ Secrets) under `key` so later objects
    /// sharing the Secret reuse it, and account for it. Returns its ref.
    pub(super) fn record_repository(
        &mut self,
        key: RepoKey,
        secret_name: &str,
        (repo_ref, repo_objects, notes): (
            serde_json::Value,
            Vec<serde_json::Value>,
            Vec<FieldNote>,
        ),
        has_unmappable: bool,
    ) -> serde_json::Value {
        self.shared.extend(repo_objects);
        self.translated.push(Translated {
            source: format!("secret/{secret_name}"),
            translation: Translation {
                objects: Vec::new(),
                notes,
                has_unmappable,
            },
        });
        self.emitted_repos.insert(key, repo_ref.clone());
        repo_ref
    }

    /// Print the mover summary and the per-field accounting on stderr.
    pub(super) fn report(&self) {
        if self.saw_restic {
            eprintln!(
                "restic sources: config only, no backup data is migrated. The kopiur repository \
                 starts empty; keep VolSync until kopiur has enough snapshots."
            );
        }
        if self.saw_kopia {
            eprintln!(
                "kopia sources: existing repository reused; all snapshots and history are kept. \
                 Keep the referenced VolSync Secret(s); retire the fork's KopiaMaintenance objects."
            );
        }
        eprintln!();
        eprint!("{}", render_notes(&self.translated));
    }

    /// Whether any translated object carries an unmappable field.
    pub(super) fn any_unmappable(&self) -> bool {
        self.translated.iter().any(|t| t.translation.has_unmappable)
    }

    /// Flat view (shared first, then each source's objects), for --apply and
    /// the stdout stream.
    pub(super) fn flat(&self) -> Vec<serde_json::Value> {
        let mut flat: Vec<serde_json::Value> = self.shared.clone();
        for g in &self.groups {
            flat.extend(g.objects.iter().cloned());
        }
        flat
    }

    /// The `--out-dir` files: `_shared.yaml` (when anything is shared) plus
    /// one file per non-empty source group, each with its own banner.
    pub(super) fn out_dir_files(&self) -> Result<Vec<(String, String)>, CliError> {
        let mut files: Vec<(String, String)> = Vec::new();
        if !self.shared.is_empty() {
            files.push((
                crate::consts::MIGRATE_SHARED_FILE.to_string(),
                render_yaml(
                    &self.shared,
                    &compose_banner(self.shared_restic, self.shared_kopia),
                )?,
            ));
        }
        for g in &self.groups {
            if g.objects.is_empty() {
                continue;
            }
            files.push((
                format!("{}.yaml", g.name),
                render_yaml(&g.objects, &compose_banner(g.restic, g.kopia))?,
            ));
        }
        Ok(files)
    }
}
