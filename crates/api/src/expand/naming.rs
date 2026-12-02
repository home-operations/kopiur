//! Naming: deterministic, length-capped names for fanned-out `Snapshot` CRs, populate
//! Jobs, cache PVCs and volume groups.

use crate::naming::short_hash;
use crate::recorded::truncate_utf8;

/// Max name length for a `Snapshot` CR produced by expansion.
///
/// **63, not 253.** The CR's name becomes the mover `Job`'s name, and
/// `io::cleanup_staged_source` finds that Job's pods by the
/// `batch.kubernetes.io/job-name` **label value**, which Kubernetes caps at 63
/// bytes. A longer name silently breaks the pvc-protection release step and
/// wedges staged-PVC teardown. Fan-out makes long names routine, so this is
/// enforced here rather than discovered in production.
pub(super) const MAX_CHILD_NAME: usize = 63;

/// The marker segment that makes a fanned-out name unambiguous.
const FANOUT_MARKER: &str = "-pvc-";

/// The deterministic name of the populate mover `Job` for one claiming PVC.
///
/// `<restore>-populate-<h8>`, capped at [`MAX_CHILD_NAME`] (63) — a Job name
/// becomes a `batch.kubernetes.io/job-name` label value, which Kubernetes caps
/// at 63 bytes.
///
/// `<h8>` is 8 hex of FNV-1a over the claiming PVC's `metadata.uid` and is
/// **never** clipped: it is what makes N claimants of one `Restore` produce N
/// distinct Jobs, and what makes a DELETED-and-re-created claim (a new uid) get a
/// fresh Job instead of adopting the dead claim's. The pre-#443 name was the
/// bare `<restore>-populate`, which is why only one claimant could ever be
/// populated; that legacy name is still driven for an adopted in-flight claim
/// (see the controller's `JobNameReuse`), never minted anew.
///
/// ```
/// # use kopiur_api::expand::populate_job_name;
/// let n = populate_job_name("restore-pg", "9f1c-uid");
/// assert!(n.starts_with("restore-pg-populate-"));
/// assert!(n.len() <= 63);
/// // Distinct claimants never collide.
/// assert_ne!(n, populate_job_name("restore-pg", "other-uid"));
/// ```
pub fn populate_job_name(restore: &str, consumer_uid: &str) -> String {
    const MARKER: &str = "-populate-";
    let tag = short_hash(consumer_uid);
    let keep = MAX_CHILD_NAME.saturating_sub(MARKER.len() + tag.len());
    format!(
        "{}{MARKER}{tag}",
        truncate_utf8(restore, keep).trim_end_matches('-')
    )
    .trim_matches('-')
    .to_string()
}

/// The deterministic name of the fanned-out `Snapshot` for one PVC.
///
/// `<base>-pvc-<slug>-<h8>`, capped at [`MAX_CHILD_NAME`].
///
/// * `<slug>` is human-legible (`<name>`, or `<namespace>-<name>` when the PVC
///   is outside the policy's namespace) and may be clipped.
/// * `<h8>` is 8 hex of FNV-1a over the exact string `"<namespace>/<name>"` and
///   is **never** clipped — it is the injectivity guarantee.
///
/// Collision-free against the three existing schemes (`<schedule>-<slot>`,
/// `<schedule>-<policy>-<slot>`, `<policy>-manual-<slot>`): each ends in a
/// dash-free 14-digit slot stamp, while a fanned name's tail after `-pvc-`
/// always contains a `-`.
///
/// This does NOT delegate to `io::staging::staged_child_name`, whose
/// `MAX_NAME_LEN - tag.len() - suffix.len() - 2` is unchecked `usize`
/// subtraction: its callers pass 4-char suffixes (`snap`, `src`), and a PVC
/// name up to 253 chars would underflow it.
///
/// ```
/// # use kopiur_api::expand::fanout_child_name;
/// let n = fanout_child_name("nightly-20260805020000", "db", "db", "pgdata");
/// assert!(n.starts_with("nightly-20260805020000-pvc-pgdata-"));
/// assert!(n.len() <= 63);
/// ```
pub fn fanout_child_name(base: &str, policy_ns: &str, pvc_ns: &str, pvc_name: &str) -> String {
    fanout_child_name_for(base, policy_ns, Some((pvc_ns, pvc_name)), None)
}

/// The marker segment naming the target repository in a multi-repo child name.
const REPO_MARKER: &str = "-repo-";

/// The deterministic child `Snapshot` name for one (source-member, repository)
/// cell of a fan-out — the general form behind [`fanout_child_name`].
///
/// * `member`: `Some((pvc_ns, pvc_name))` for a selector-expanded member,
///   `None` for a policy whose single source needs no per-PVC expansion.
/// * `repo`: `Some(ref)` for a multi-repository fan-out child, `None` for the
///   classic single-repo shapes.
///
/// The four combinations produce:
///
/// | member | repo | name |
/// |--------|------|------|
/// | `None` | `None` | `<base>` — the legacy non-fanned name, byte-identical |
/// | `Some` | `None` | `<base>-pvc-<pslug>-<h8>` — byte-identical to the legacy [`fanout_child_name`] |
/// | `None` | `Some` | `<base>-repo-<rslug>-<h8>` |
/// | `Some` | `Some` | `<base>-pvc-<pslug>-repo-<rslug>-<h8>` |
///
/// `<h8>` is FNV-1a over the newline-framed FULL unclipped tuple — `base`,
/// then (when present) `"<pvc_ns>/<pvc_name>"`, then (when present) the
/// normalized [`repo_key`](crate::common::repo_key) — so clipping any legible
/// segment never merges two distinct cells, and a policy slug that happens to
/// contain `-repo-` (pslug `x-repo-y` vs pslug `x` + rslug `y`) still yields
/// distinct names because the hash inputs differ. Markers and the tag are
/// NEVER clipped; when over budget the clip order is base → pslug → rslug.
/// Always ≤ [`MAX_CHILD_NAME`] (63).
///
/// The legacy hash input for `repo: None` is exactly the pre-multi-repo
/// `"{base}\n{pvc_ns}/{pvc_name}"` — pinned by golden tests.
pub fn fanout_child_name_for(
    base: &str,
    policy_ns: &str,
    member: Option<(&str, &str)>,
    repo: Option<&crate::common::RepositoryRef>,
) -> String {
    // (normalized repo_key for the hash, legible slug for the name).
    let repo = repo.map(|r| (crate::common::repo_key(r, policy_ns), r.name.as_str()));
    match (member, repo) {
        // Legacy single child: the name IS the base (already ≤63 for every
        // caller-produced base; clipped defensively, identical when in budget).
        (None, None) => truncate_utf8(base, MAX_CHILD_NAME)
            .trim_matches('-')
            .to_string(),
        (Some((pvc_ns, pvc_name)), repo) => {
            member_child_name(base, policy_ns, pvc_ns, pvc_name, repo.as_ref())
        }
        (None, Some((rkey, repo_name))) => {
            // <base>-repo-<rslug>-<h8>
            let tag = short_hash(&format!("{base}\n{rkey}"));
            let rslug = sanitize_dns1123(repo_name);
            let fixed = REPO_MARKER.len() + 1 + tag.len();
            let mut base_keep = base.len();
            let mut rslug_keep = rslug.len();
            if fixed + base_keep + rslug_keep > MAX_CHILD_NAME {
                let room = MAX_CHILD_NAME.saturating_sub(fixed);
                // Clip base first (every sibling shares it), rslug second.
                rslug_keep = rslug_keep.min(room / 3);
                base_keep = base_keep.min(room.saturating_sub(rslug_keep));
            }
            format!(
                "{}{REPO_MARKER}{}-{tag}",
                truncate_utf8(base, base_keep),
                truncate_utf8(&rslug, rslug_keep)
            )
            .trim_matches('-')
            .to_string()
        }
    }
}

/// The `member: Some(..)` arm of [`fanout_child_name_for`]: the legacy
/// `-pvc-` form (`rkey: None`, byte-identical to the pre-multi-repo
/// [`fanout_child_name`]) and the combined `-pvc-…-repo-…` form.
fn member_child_name(
    base: &str,
    policy_ns: &str,
    pvc_ns: &str,
    pvc_name: &str,
    repo: Option<&(String, &str)>,
) -> String {
    // The tag hashes the BASE as well as the PVC (and, for a multi-repo child,
    // the repo key). That is not belt-and-braces: `base` is
    // `<schedule>-<YYYYMMDDHHMMSS>` and it is the part that gets CLIPPED when
    // the name is too long, so a tag over the PVC alone leaves two different
    // slots of the same schedule+PVC with byte-identical names. The schedule
    // server-side-applies with force and only skips *terminating* twins, so
    // the second fire would re-apply onto the already-`Succeeded` first
    // Snapshot, `run_decision` would return `SucceededSteadyState`, and no
    // mover Job would ever launch — a whole backup slot vanishing with no
    // error anywhere.
    let tag = match repo {
        None => short_hash(&format!("{base}\n{pvc_ns}/{pvc_name}")),
        Some((rkey, _)) => short_hash(&format!("{base}\n{pvc_ns}/{pvc_name}\n{rkey}")),
    };

    let slug_full = if pvc_ns == policy_ns {
        pvc_name.to_string()
    } else {
        format!("{pvc_ns}-{pvc_name}")
    };
    let slug = sanitize_dns1123(&slug_full);

    match repo {
        None => {
            // Budget: base + "-pvc-" + slug + "-" + tag. Clip `base` first (it
            // is the most redundant part — every sibling shares it), then the
            // slug. Never the tag or the marker.
            let fixed = FANOUT_MARKER.len() + 1 + tag.len();
            let mut base_keep = base.len();
            let mut slug_keep = slug.len();
            if fixed + base_keep + slug_keep > MAX_CHILD_NAME {
                let room = MAX_CHILD_NAME.saturating_sub(fixed);
                // Give the slug up to a third of the room, the base the rest.
                slug_keep = slug_keep.min(room / 3);
                base_keep = base_keep.min(room.saturating_sub(slug_keep));
            }
            let name = format!(
                "{}{FANOUT_MARKER}{}-{tag}",
                truncate_utf8(base, base_keep),
                truncate_utf8(&slug, slug_keep)
            );
            // A clip can leave a trailing '-', which is not a legal DNS-1123 name.
            name.trim_matches('-').to_string()
        }
        Some((_, repo_name)) => {
            // Combined form: base + "-pvc-" + pslug + "-repo-" + rslug + "-" +
            // tag. Overhead 5+6+1+8 = 20, room 43. Clip base → pslug → rslug.
            let rslug = sanitize_dns1123(repo_name);
            let fixed = FANOUT_MARKER.len() + REPO_MARKER.len() + 1 + tag.len();
            let mut base_keep = base.len();
            let mut pslug_keep = slug.len();
            let mut rslug_keep = rslug.len();
            if fixed + base_keep + pslug_keep + rslug_keep > MAX_CHILD_NAME {
                let room = MAX_CHILD_NAME.saturating_sub(fixed);
                rslug_keep = rslug_keep.min(room / 3);
                pslug_keep = pslug_keep.min(room.saturating_sub(rslug_keep) / 2);
                base_keep = base_keep.min(room.saturating_sub(rslug_keep + pslug_keep));
            }
            format!(
                "{}{FANOUT_MARKER}{}{REPO_MARKER}{}-{tag}",
                truncate_utf8(base, base_keep),
                truncate_utf8(&slug, pslug_keep),
                truncate_utf8(&rslug, rslug_keep)
            )
            .trim_matches('-')
            .to_string()
        }
    }
}

/// The kopia-cache PVC name for one (policy, repository) cell.
///
/// A kopia client cache is REPOSITORY-SPECIFIC state (indexes, metadata, owned
/// blobs of ONE repository), and the mover mounts it at a fixed
/// `KOPIA_CACHE_DIRECTORY` — so a multi-repo policy's children must not share
/// one PVC or they poison each other's cache. Hence:
///
/// * `repo: None` — the classic single-repo cache: `kopiur-cache-<policy>`,
///   byte-identical to the pre-multi-repo name (including its historical lack
///   of a length cap — an existing PVC must keep matching by name).
/// * `repo: Some(_)` — a pinned child of a multi-repo policy:
///   `kopiur-cache-<policy>-<rslug>-<h6>`, where `<h6>` is 6 hex of FNV-1a
///   over the normalized [`repo_key`](crate::common::repo_key) (never
///   clipped — the injectivity guarantee, same family as
///   [`fanout_child_name_for`]) and the whole name is capped at 63 (RFC 1123
///   label, the same Job-label bound child names honor). Clip order:
///   policy slug first, then rslug; marker dashes and the tag never.
///
/// Ownership stays the policy in both shapes (the caller's concern).
pub fn cache_pvc_name(
    policy_name: &str,
    policy_ns: &str,
    repo: Option<&crate::common::RepositoryRef>,
) -> String {
    const PREFIX: &str = "kopiur-cache-";
    let Some(repo) = repo else {
        return format!("{PREFIX}{policy_name}");
    };
    let rkey = crate::common::repo_key(repo, policy_ns);
    // h6: the `short_hash` family hash, truncated to 6 hex — enough to disambiguate a
    // policy's ≤8 repositories while keeping the legible slugs roomy.
    let tag: String = short_hash(&rkey).chars().take(6).collect();
    let pslug = sanitize_dns1123(policy_name);
    let rslug = sanitize_dns1123(&repo.name);
    let fixed = PREFIX.len() + 2 + tag.len(); // two joining dashes + tag
    let mut pslug_keep = pslug.len();
    let mut rslug_keep = rslug.len();
    if fixed + pslug_keep + rslug_keep > MAX_CHILD_NAME {
        let room = MAX_CHILD_NAME.saturating_sub(fixed);
        rslug_keep = rslug_keep.min(room / 3);
        pslug_keep = pslug_keep.min(room.saturating_sub(rslug_keep));
    }
    // Trim any clip-produced trailing '-' per segment (a doubled dash is not a
    // legal-name problem, but keeping segments clean avoids `--` cosmetics; the
    // never-clipped tag carries injectivity regardless).
    format!(
        "{PREFIX}{}-{}-{tag}",
        truncate_utf8(&pslug, pslug_keep).trim_end_matches('-'),
        truncate_utf8(&rslug, rslug_keep).trim_end_matches('-')
    )
    .trim_matches('-')
    .to_string()
}

/// Lowercase, replacing anything outside `[a-z0-9-]` with `-`.
fn sanitize_dns1123(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}
