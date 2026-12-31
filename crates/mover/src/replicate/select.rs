//! The pure identity-selection and key-set kernels: which source identities a
//! run covers (component globs), the `(identity, startTime)` keys it must copy,
//! and the mandatory post-verify of what arrived.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use kopiur_kopia::SnapshotListEntry;

use crate::workspec::IdentityMatcherSpec;

/// A kopia source identity as the structured triple `(username, hostname,
/// source_path)` — matching is ALWAYS on the triple, never on a rendered
/// string (a `@`/`:` inside a component must not confuse selection).
pub type IdentityTriple = (String, String, String);

/// The idempotency key `kopia snapshot migrate` copies under: the identity
/// triple plus the (preserved) `startTime`.
pub type SnapKey = (IdentityTriple, DateTime<Utc>);

/// The structured triple of a listing entry.
pub fn entry_triple(e: &SnapshotListEntry) -> IdentityTriple {
    (
        e.source.user_name.clone(),
        e.source.host.clone(),
        e.source.path.clone(),
    )
}

/// Render a triple as kopia's `username@hostname:path` source spec (the form
/// `snapshot migrate --sources` matches against).
pub fn triple_spec(t: &IdentityTriple) -> String {
    format!("{}@{}:{}", t.0, t.1, t.2)
}

/// The ONE component-glob matcher, re-exported from `kopiur_api` — the SAME
/// function admission validates patterns against
/// ([`kopiur_api::snapshot_replication::component_glob_matches`]), so what the
/// webhook admitted and what this mover selects cannot fork. Semantics per the
/// CRD's `IdentityMatcher` docs: anchored per-component, `*` = any run of
/// characters (including none — matching is per structured identity component,
/// so there is no separator for it to "cross"), `?` = exactly one character,
/// everything else literal.
pub use kopiur_api::snapshot_replication::component_glob_matches;

/// Whether one matcher matches a triple: every PRESENT field must
/// component-glob-match its component; an absent field matches anything. An
/// all-absent matcher (webhook-refused upstream) defensively matches NOTHING
/// — an invalid matcher must never select (or exclude) everything.
pub fn matcher_matches(m: &IdentityMatcherSpec, t: &IdentityTriple) -> bool {
    if m.username.is_none() && m.hostname.is_none() && m.source_path.is_none() {
        return false;
    }
    m.username
        .as_deref()
        .is_none_or(|p| component_glob_matches(p, &t.0))
        && m.hostname
            .as_deref()
            .is_none_or(|p| component_glob_matches(p, &t.1))
        && m.source_path
            .as_deref()
            .is_none_or(|p| component_glob_matches(p, &t.2))
}

/// The complete snapshots of a listing. Every key-set kernel below reads
/// through this, so an incomplete checkpoint is never a replicable identity,
/// an expected key, or a copy correspondence — even if a caller hands in a raw
/// [`KopiaClient::snapshot_list_all_with_incomplete`] listing.
///
/// [`KopiaClient::snapshot_list_all_with_incomplete`]: kopiur_kopia::KopiaClient::snapshot_list_all_with_incomplete
pub(super) fn complete(entries: &[SnapshotListEntry]) -> impl Iterator<Item = &SnapshotListEntry> {
    entries.iter().filter(|e| e.incomplete_reason().is_none())
}

/// Select the identities a replication run covers: an identity is selected
/// when it matches ANY include matcher (an empty include list includes every
/// identity) and NO exclude matcher (exclude always wins). Pure over the
/// listing entries' structured triples.
pub fn select_identities(
    include: &[IdentityMatcherSpec],
    exclude: &[IdentityMatcherSpec],
    entries: &[SnapshotListEntry],
) -> BTreeSet<IdentityTriple> {
    complete(entries)
        .map(entry_triple)
        .filter(|t| identity_matches(include, exclude, t))
        .collect()
}

/// The run's identity rule, shared by [`select_identities`] and
/// [`incomplete_skipped`]: ANY include matcher (an empty include list includes
/// every identity) and NO exclude matcher (exclude always wins).
fn identity_matches(
    include: &[IdentityMatcherSpec],
    exclude: &[IdentityMatcherSpec],
    t: &IdentityTriple,
) -> bool {
    let included = include.is_empty() || include.iter().any(|m| matcher_matches(m, t));
    included && !exclude.iter().any(|m| matcher_matches(m, t))
}

/// The `(triple, startTime)` keys of `entries` restricted to `selected`
/// identities. When `latest_only`, only the NEWEST startTime per identity is
/// kept — mirroring what `snapshot migrate --latest-only` copies.
///
/// Incomplete checkpoints are excluded (see [`complete`]). kopia's JSON
/// listing DOES emit them without `--incomplete` — that flag filters only the
/// text output — and a checkpoint never arrives via migrate (issue #477).
pub fn expected_keys(
    entries: &[SnapshotListEntry],
    selected: &BTreeSet<IdentityTriple>,
    latest_only: bool,
) -> BTreeSet<SnapKey> {
    let mut all: BTreeSet<SnapKey> = complete(entries)
        .filter(|e| selected.contains(&entry_triple(e)))
        .map(|e| (entry_triple(e), e.start_time))
        .collect();
    if latest_only {
        let mut newest: BTreeMap<IdentityTriple, DateTime<Utc>> = BTreeMap::new();
        for (t, s) in &all {
            let e = newest.entry(t.clone()).or_insert(*s);
            if *s > *e {
                *e = *s;
            }
        }
        all.retain(|(t, s)| newest.get(t) == Some(s));
    }
    all
}

/// The `(triple, startTime)` keys of a listing, unrestricted — the
/// mirror-source correlation set uses the source's FULL key set, so a copy
/// row is never deleted merely because the selection was narrowed while its
/// snapshot still exists on the source.
pub fn all_keys(entries: &[SnapshotListEntry]) -> BTreeSet<SnapKey> {
    complete(entries)
        .map(|e| (entry_triple(e), e.start_time))
        .collect()
}

/// The INCOMPLETE manifests (kopia checkpoints an interrupted `snapshot
/// create` left behind) in a raw source listing whose identity the run's
/// include/exclude matchers cover — what the run deliberately did not
/// replicate, for the `incompleteSkipped` stat and the operator warning.
/// `kopia snapshot migrate` never lands a checkpoint as a complete snapshot,
/// so counting one as expected would fail the post-verify on every run
/// forever (issue #477).
///
/// Scoped by the MATCHERS, not by [`select_identities`]: selection only sees
/// complete snapshots, so an identity whose only manifest is a checkpoint (an
/// interrupted first backup) is never selected. Deriving this from the
/// selection would hide exactly that case, and a checkpoint-only source would
/// replicate "nothing" in silence.
pub fn incomplete_skipped<'a>(
    include: &[IdentityMatcherSpec],
    exclude: &[IdentityMatcherSpec],
    entries: &'a [SnapshotListEntry],
) -> Vec<&'a SnapshotListEntry> {
    entries
        .iter()
        .filter(|e| e.incomplete_reason().is_some())
        .filter(|e| identity_matches(include, exclude, &entry_triple(e)))
        .collect()
}

/// The keys of a destination listing, restricted to `selected` identities.
pub fn dest_keys(
    entries: &[SnapshotListEntry],
    selected: &BTreeSet<IdentityTriple>,
) -> BTreeSet<SnapKey> {
    complete(entries)
        .filter(|e| selected.contains(&entry_triple(e)))
        .map(|e| (entry_triple(e), e.start_time))
        .collect()
}

/// The mandatory post-verify: every expected `(identity, startTime)` pair the
/// selection implied (see [`expected_keys`]) that is NOT present on the
/// destination after the migrate. kopia exits 0 even when a per-source
/// migration failed (its goroutines only log), so a non-empty result is the
/// REAL failure signal. Sorted for deterministic messages.
pub fn missing_after_migrate(
    source: &[SnapshotListEntry],
    selected: &BTreeSet<IdentityTriple>,
    dest_after: &[SnapshotListEntry],
    latest_only: bool,
) -> Vec<SnapKey> {
    let expected = expected_keys(source, selected, latest_only);
    let have = dest_keys(dest_after, selected);
    expected.difference(&have).cloned().collect()
}

/// The copies that lack files the source snapshot has. **Pure.**
///
/// When kopia cannot read some of a source's files, `snapshot migrate` still
/// saves the copy without them, exits 0, and calls it "already migrated" from
/// then on, so neither the post-verify nor a later run notices.
///
/// A healthy copy reports no unreadable file, even one of a backup that skipped
/// files itself: it reads the source snapshot, where those are simply absent. The
/// exception is a destination seeded blob by blob. It holds the source's own
/// manifests, counts included, which the identical root object gives away.
pub fn damaged_copies<'a>(
    source: &[SnapshotListEntry],
    selected: &BTreeSet<IdentityTriple>,
    dest: &'a [SnapshotListEntry],
) -> Vec<&'a SnapshotListEntry> {
    fn root(e: &SnapshotListEntry) -> Option<&str> {
        e.root_entry.as_ref().map(|r| r.obj.as_str())
    }
    let on_source: BTreeMap<SnapKey, &SnapshotListEntry> = complete(source)
        .map(|e| ((entry_triple(e), e.start_time), e))
        .collect();
    complete(dest)
        .filter(|e| selected.contains(&entry_triple(e)))
        .filter(|e| {
            on_source
                .get(&(entry_triple(e), e.start_time))
                .is_some_and(|original| {
                    let same_manifest = root(e).is_some() && root(e) == root(original);
                    e.unreadable_entries() > 0 && !same_manifest
                })
        })
        .collect()
}

/// Name (up to 10) damaged copies in the log. Every run repeats this: the damage
/// does not go away by itself. It does not suggest deleting them: a seed never
/// runs again and `latestOnly` only copies the newest snapshot, so the partial
/// copy may be all there will ever be.
pub fn warn_damaged(damaged: &[&SnapshotListEntry]) {
    if damaged.is_empty() {
        return;
    }
    let sample = damaged
        .iter()
        .take(10)
        .map(|e| {
            format!(
                "{}@{} (id {}, {} unreadable)",
                e.source.identity(),
                e.start_time.to_rfc3339(),
                e.id,
                e.unreadable_entries()
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    tracing::warn!(
        count = damaged.len(),
        %sample,
        "copies are missing files that kopia could not read from the source; the partial copies \
         are kept. Fix: check the source with `kopia snapshot verify`"
    );
}

/// A capped, human-readable `identity@startTime` sample list for the
/// [`crate::error::ReplicationError::MigrateIncomplete`] message.
pub fn missing_sample(missing: &[SnapKey], cap: usize) -> String {
    missing
        .iter()
        .take(cap)
        .map(|(t, s)| format!("{}@{}", triple_spec(t), s.to_rfc3339()))
        .collect::<Vec<_>>()
        .join(", ")
}

// --- copy-CR naming + builder (pure) ---------------------------------------
