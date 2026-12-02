//! The YAML banner heading every emitted stream/file, composed from the movers
//! actually seen.

/// Banner header shared by every run.
pub(super) const BANNER_HEADER: &str = "\
# ============================================================================
# kopiur migrate volsync";

/// The restic paragraph. Loud on purpose: the most dangerous misunderstanding
/// of the restic path is thinking it moves data.
pub(super) const BANNER_RESTIC: &str = "\
#
# restic sources: config only
#
# No backup data is migrated: a restic repository is not a kopia repository,
# so the kopiur repository below starts empty. Keep VolSync until kopiur has
# enough snapshots for your recovery needs.";

/// The kopia (fork) paragraph: the opposite story — data preserved, Secret
/// referenced in place, identity continuity.
pub(super) const BANNER_KOPIA: &str = "\
#
# kopia sources: existing repository reused
#
# The Repository below connects to the existing kopia repository, so all
# snapshots are kept and history continues under the same identity. Keep the
# referenced VolSync Secret(s): kopiur reads the password from them. kopiur
# takes over maintenance, so retire the fork's KopiaMaintenance objects and
# ReplicationSources once kopiur is healthy.";

/// Banner footer shared by every run.
pub(super) const BANNER_FOOTER: &str = "\
#
# Review the per-field accounting printed on stderr before applying.
# ============================================================================";

/// Compose the banner from the movers actually seen — mixed runs carry both
/// paragraphs. Pure.
pub(super) fn compose_banner(saw_restic: bool, saw_kopia: bool) -> String {
    let mut banner = String::from(BANNER_HEADER);
    if saw_restic {
        banner.push('\n');
        banner.push_str(BANNER_RESTIC);
    }
    if saw_kopia {
        banner.push('\n');
        banner.push_str(BANNER_KOPIA);
    }
    banner.push('\n');
    banner.push_str(BANNER_FOOTER);
    banner
}
