use super::*;

// --- capped_name (generated names stay valid DNS labels) -----------------

#[test]
fn capped_name_passes_short_names_through() {
    assert_eq!(capped_name("app-nightly-delete"), "app-nightly-delete");
}

#[test]
fn capped_name_caps_long_names_uniquely_and_deterministically() {
    let long_a = format!("{}-snap-a-delete", "n".repeat(80));
    let long_b = format!("{}-snap-b-delete", "n".repeat(80));
    let a = capped_name(&long_a);
    assert!(a.len() <= 63, "{} chars", a.len());
    assert_eq!(a, capped_name(&long_a), "deterministic across reconciles");
    assert_ne!(a, capped_name(&long_b), "distinct inputs stay distinct");
}

#[test]
fn capped_name_hash_is_pinned_across_toolchains() {
    // The exact FNV-1a output is load-bearing: it names on-cluster objects,
    // so an accidental algorithm change would rename (and leak) them on
    // upgrade. Pin a literal.
    let long_a = format!("{}-snap-a-delete", "n".repeat(80));
    assert!(capped_name(&long_a).ends_with("-78b92bff1e6d5c26"));
}

// --- capped_job_name / legacy_job_name (#547) ---------------------------

/// A DNS-1123 subdomain whose every label is a valid DNS label (what a Job
/// name must be).
fn is_dns1123_subdomain(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.split('.').all(|l| {
            !l.is_empty()
                && l.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                && !l.starts_with('-')
                && !l.ends_with('-')
        })
}

#[test]
fn capped_job_name_passes_names_within_the_budget_through() {
    for n in ["nas-discovery", "db-1-pin", &"a".repeat(57)] {
        assert_eq!(capped_job_name(n), n);
    }
}

#[test]
fn capped_job_name_leaves_room_for_the_pod_group_template_suffix() {
    for len in [58, 63, 64, 100, 300] {
        let full = format!("{}-pin", "s".repeat(len));
        let n = capped_job_name(&full);
        assert!(n.len() <= kopiur_api::consts::JOB_NAME_MAX, "{n}");
        assert!(n.len() + "-pgt-0".len() <= 63, "{n}");
        assert!(is_dns1123_subdomain(&n), "{n}");
        assert_eq!(n, capped_job_name(&full), "deterministic");
    }
    // Distinct inputs that share the kept prefix stay distinct.
    let a = capped_job_name(&format!("{}-a", "x".repeat(70)));
    let b = capped_job_name(&format!("{}-b", "x".repeat(70)));
    assert_ne!(a, b);
}

#[test]
fn capped_job_name_never_leaves_a_dot_dash_seam() {
    // A dotted CR name clipped right after a '.' must not yield `.-<hash>`.
    let full = format!("{}.{}", "a".repeat(39), "b".repeat(40));
    let n = capped_job_name(&full);
    assert!(is_dns1123_subdomain(&n), "{n}");
}

#[test]
fn capped_job_name_hash_is_pinned_across_toolchains() {
    // It names on-cluster Jobs that are looked up by name: pin a literal.
    let n = capped_job_name(&format!("{}-pin", "n".repeat(80)));
    assert_eq!(n, format!("{}-a3acdf9e0ac9ea17", "n".repeat(40)));
}

#[test]
fn legacy_job_name_only_when_the_schemes_disagree() {
    assert_eq!(legacy_job_name("nas-discovery", "nas-discovery"), None);
    let legacy = format!("{}-discovery", "r".repeat(50)); // 60 chars: was valid
    let current = capped_job_name(&legacy);
    assert_eq!(legacy_job_name(&legacy, &current), Some(legacy.clone()));
    // A >63 legacy name could never have been created: no lookup.
    let impossible = format!("{}-pin", "s".repeat(70));
    assert_eq!(
        legacy_job_name(&impossible, &capped_job_name(&impossible)),
        None
    );
}

// --- snapdel_cache_pvc_name (#582) --------------------------------------

fn rref(kind: RepositoryKind, ns: Option<&str>, name: &str) -> RepositoryRef {
    RepositoryRef {
        kind,
        name: name.into(),
        namespace: ns.map(str::to_string),
    }
}

fn is_dns1123_label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

#[test]
fn snapdel_cache_pvc_name_is_per_repository_and_dns_safe() {
    let garage = rref(RepositoryKind::ClusterRepository, None, "garage");
    let n = snapdel_cache_pvc_name(&garage);
    assert_eq!(n, format!("kopiur-cache-snapdel-{}", repo_label(&garage)));
    assert!(is_dns1123_label(&n), "{n}");
    assert_eq!(n, snapdel_cache_pvc_name(&garage), "deterministic");
    // Never the Maintenance PVC (`kopiur-cache-<maintenance>`) for the same repo.
    assert_ne!(n, "kopiur-cache-garage");
    // A namespaced Repository of the same name gets its own cache.
    assert_ne!(
        n,
        snapdel_cache_pvc_name(&rref(RepositoryKind::Repository, Some("b"), "garage"))
    );
    assert_ne!(
        snapdel_cache_pvc_name(&rref(RepositoryKind::Repository, Some("a"), "garage")),
        snapdel_cache_pvc_name(&rref(RepositoryKind::Repository, Some("b"), "garage"))
    );
}

#[test]
fn snapdel_cache_pvc_name_bounds_long_and_dotted_repository_names() {
    let dotted = rref(
        RepositoryKind::ClusterRepository,
        None,
        "s3.eu-central-1.backups.example.com.very-long-bucket-name-here",
    );
    let n = snapdel_cache_pvc_name(&dotted);
    assert!(is_dns1123_label(&n), "{n} ({} chars)", n.len());
}

// --- short_hash -----------------------------------------------------------

#[test]
fn short_hash_is_pinned_across_toolchains() {
    // Same reasoning: maintenance/verify/replication Job names embed this
    // hash when the CR name exceeds the budget. Pin a literal.
    assert_eq!(short_hash("postgres-data"), "5a5d7a49");
}

// --- wide_hash ------------------------------------------------------------

#[test]
fn wide_hash_is_pinned_and_agrees_with_short_hash_on_the_low_word() {
    // It names on-cluster objects and keys persisted status stamps, so the
    // exact FNV-1a output is load-bearing: an algorithm change would rename
    // every verify Job and orphan every member stamp on upgrade.
    assert_eq!(wide_hash("/pvc/data-a"), "87e3ae7d6b672648");
    assert_eq!(wide_hash("/pvc/data-a").len(), 16);
    // Same hash, two renderings: the low 32 bits ARE `short_hash`.
    for s in ["/pvc/data-a", "postgres-data", ""] {
        assert!(
            wide_hash(s).ends_with(&short_hash(s)),
            "{s}: {} vs {}",
            wide_hash(s),
            short_hash(s)
        );
    }
}

// --- repo_tag6 ------------------------------------------------------------

#[test]
fn repo_tag6_is_pinned_stable_and_label_safe() {
    // Names on-cluster Jobs and rides a label value: pin a literal so an
    // algorithm change can never silently rename verify slots on upgrade.
    let tag = repo_tag6("Repository/backups/nas");
    assert_eq!(tag, &short_hash("Repository/backups/nas")[..6]);
    assert_eq!(tag.len(), 6);
    assert!(tag.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(tag, repo_tag6("Repository/backups/nas"), "deterministic");
    assert_ne!(
        tag,
        repo_tag6("ClusterRepository/nas"),
        "distinct repos stay distinct"
    );
}

// --- suffixed_job_name (the one ≤52 slot/run Job-name scheme) ------------

#[test]
fn suffixed_job_name_golden() {
    // Short stem: passthrough.
    assert_eq!(
        suffixed_job_name("offsite", "-repl-1767225600"),
        "offsite-repl-1767225600"
    );
    // Stem exactly at budget (52 - 16-byte suffix = 36): still passthrough.
    let at_budget = "a".repeat(36);
    let n = suffixed_job_name(&at_budget, "-repl-1767225600");
    assert_eq!(n, format!("{at_budget}-repl-1767225600"));
    assert_eq!(n.len(), 52);
    // One byte over budget: truncated + hashed, total still ≤ 52.
    let over = "a".repeat(37);
    let n = suffixed_job_name(&over, "-repl-1767225600");
    assert_eq!(
        n,
        format!("{}-{}-repl-1767225600", "a".repeat(27), short_hash(&over))
    );
    assert_eq!(n.len(), 52);
    // A 60-char stem: the literal pins the FNV-1a hash + truncation (these names
    // are lookup keys for in-flight Jobs — any change double-spawns a slot).
    let long = "x".repeat(60);
    let n = suffixed_job_name(&long, "-srepl-1767225600");
    assert_eq!(n, "xxxxxxxxxxxxxxxxxxxxxxxxxx-2cf0af95-srepl-1767225600");
    assert!(n.len() <= 52, "{} chars", n.len());
    // The suffix is appended WHOLE even when the budget is exhausted.
    let n = suffixed_job_name("pg", &format!("-{}", "9".repeat(60)));
    assert!(n.ends_with(&"9".repeat(60)));
}
