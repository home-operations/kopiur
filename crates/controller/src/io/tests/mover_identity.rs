use super::*;

// --- mover RBAC minting (ADR §4.12): the controller mints a least-privilege
// mover SA + RoleBinding in each mover Job's namespace, because the Job runs in
// the workload namespace where the operator SA does not exist. The pure builders
// are asserted here; the live apply is covered by e2e. ---

#[test]
fn mover_service_account_is_named_and_namespaced_and_managed() {
    let sa = build_mover_service_account("trilium", "kopiur-mover");
    assert_eq!(sa.metadata.name.as_deref(), Some("kopiur-mover"));
    assert_eq!(sa.metadata.namespace.as_deref(), Some("trilium"));
    let labels = sa.metadata.labels.expect("managed labels");
    assert_eq!(
        labels
            .get("app.kubernetes.io/managed-by")
            .map(String::as_str),
        Some("kopiur")
    );
    assert_eq!(
        labels
            .get("app.kubernetes.io/component")
            .map(String::as_str),
        Some("mover")
    );
}

#[test]
fn mover_rolebinding_binds_the_namespaced_sa_to_the_named_role() {
    let rb = build_mover_rolebinding("trilium", "kopiur-mover", "ClusterRole", "kopiur-mover");
    // Binding lives in the workload namespace.
    assert_eq!(rb.metadata.namespace.as_deref(), Some("trilium"));
    // roleRef points at the chart-shipped ClusterRole by name.
    assert_eq!(rb.role_ref.api_group, "rbac.authorization.k8s.io");
    assert_eq!(rb.role_ref.kind, "ClusterRole");
    assert_eq!(rb.role_ref.name, "kopiur-mover");
    // The single subject is the minted SA in this namespace (not the operator's).
    let subjects = rb.subjects.expect("one subject");
    assert_eq!(subjects.len(), 1);
    assert_eq!(subjects[0].kind, "ServiceAccount");
    assert_eq!(subjects[0].name, "kopiur-mover");
    assert_eq!(subjects[0].namespace.as_deref(), Some("trilium"));
}

#[test]
fn mover_rolebinding_uses_role_kind_for_namespaced_install() {
    // A namespaced install binds to a Role (in the operator namespace), not a
    // cluster-scoped ClusterRole.
    let rb = build_mover_rolebinding("apps", "kopiur-mover", "Role", "kopiur-mover");
    assert_eq!(rb.role_ref.kind, "Role");
}

// --- workload-identity run identity (ADR §4.11): a backend with
// `auth.workloadIdentity` runs the mover as the USER'S ServiceAccount. The
// controller never creates that SA (its cloud annotations are the user's
// federation contract) — it preflights it and binds the mover role to it. ---

#[test]
fn wi_rolebinding_binds_the_user_sa_under_a_distinct_name() {
    let rb = build_wi_rolebinding("trilium", "backup-mover", "ClusterRole", "kopiur-mover");
    // A name distinct from the minted-SA binding (named after the mover SA), so
    // the two server-side applies can never clobber each other.
    assert_eq!(
        rb.metadata.name.as_deref(),
        Some("kopiur-mover-wi-backup-mover")
    );
    assert_eq!(rb.metadata.namespace.as_deref(), Some("trilium"));
    assert_eq!(rb.role_ref.name, "kopiur-mover");
    let subjects = rb.subjects.expect("one subject");
    assert_eq!(subjects.len(), 1);
    assert_eq!(subjects[0].name, "backup-mover");
    assert_eq!(subjects[0].namespace.as_deref(), Some("trilium"));
}

#[test]
fn wi_rolebinding_name_truncates_long_sa_names_with_a_stable_hash() {
    let long_sa = "a".repeat(260);
    let name = wi_rolebinding_name(&long_sa);
    assert!(name.len() <= 253, "got {} chars", name.len());
    assert!(name.starts_with("kopiur-mover-wi-a"));
    // Deterministic: the same SA always yields the same binding name (SSA idempotence).
    assert_eq!(name, wi_rolebinding_name(&long_sa));
    // Distinct long names stay distinct (the hash carries the difference).
    assert_ne!(name, wi_rolebinding_name(&format!("{}b", "a".repeat(259))));
}

/// Sprig's `trunc <limit> | trimSuffix "-"` — the chart's own two steps,
/// reproduced so the test computes what Helm computes rather than what we hope it
/// does. `trunc` is a byte prefix; `trimSuffix "-"` removes exactly ONE dash.
fn sprig_trunc_trim(s: &str, limit: usize) -> String {
    let cut = &s[..s.len().min(limit)];
    cut.strip_suffix('-').unwrap_or(cut).to_string()
}

/// `kopiur.moverBaseName`: the chart's shared mover stem.
fn chart_mover_base(fullname: &str) -> String {
    sprig_trunc_trim(fullname, MOVER_BASE_NAME_MAX)
}

/// A valid DNS-1123 subdomain of at most 63 bytes — what every mover
/// ServiceAccount / Role / ClusterRole / RoleBinding name has to be.
fn is_dns1123_subdomain_63(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .next_back()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

#[test]
fn snapshot_replication_mover_name_derives_from_the_generic_role() {
    // The default chart wiring (`<moverBaseName>-mover`) yields the exact name
    // `gen-rbac` ships and the chart's snapshotReplicationMoverName helper
    // renders, so the runtime binding always references an existing role.
    assert_eq!(
        snapshot_replication_mover_name("kopiur-mover"),
        "kopiur-snapshot-replication-mover"
    );
    assert_eq!(
        snapshot_replication_mover_name("myrelease-kopiur-mover"),
        "myrelease-kopiur-snapshot-replication-mover"
    );
    // A custom role name without the conventional suffix still derives
    // deterministically (and distinctly from the generic role) — the suffix is
    // appended whole rather than shortened, because the suffix is the only thing
    // separating two roles that must never share an identity.
    assert_eq!(
        snapshot_replication_mover_name("custom-role"),
        "custom-role-snapshot-replication-mover"
    );
}

#[test]
fn stream_mover_name_derives_from_the_generic_role() {
    assert_eq!(stream_mover_name("kopiur-mover"), "kopiur-stream-mover");
    assert_eq!(
        stream_mover_name("myrelease-kopiur-mover"),
        "myrelease-kopiur-stream-mover"
    );
    assert_eq!(stream_mover_name("custom-role"), "custom-role-stream-mover");
}

/// THE regression test for the stream mover's roleRef.
///
/// The controller only ever sees `KOPIUR_MOVER_CLUSTERROLE` — the chart's
/// `kopiur.moverName` — and derives the two dedicated mover identities from it. If
/// the derivation and the chart disagree at ANY `fullname` length, or if two of the
/// three names collapse onto one, the failure is a silent privilege merge, not a
/// 404: a RoleBinding whose `roleRef` resolves to the GENERIC mover role passes
/// escalation prevention and applies cleanly, and the stream Job then runs on the
/// ServiceAccount every ordinary mover Job uses. At `fullname` 62-63 the CHART
/// itself used to render the `pods/exec` stream role and the generic mover role
/// under one object name, so template file ordering decided whether every ordinary
/// mover Job in every namespace inherited `pods/exec`.
///
/// So this sweeps the whole reachable band and asserts THREE properties, not one:
///  1. the chart's name equals what the controller derives from the chart's mover
///     name (both sides agree);
///  2. all three names are pairwise distinct (privilege separation survives the
///     cap);
///  3. every emitted name is a valid ≤63-byte DNS-1123 subdomain.
///
/// The old version of this test fed `"r".repeat(80) + "-mover"` — an 86-byte base
/// the chart can never emit — so it only ever exercised the unreachable case, and
/// asserted that `trunc 63` was PRESENT in the template rather than that the two
/// sides agreed.
#[test]
fn mover_identity_names_agree_with_the_chart_at_every_length() {
    // `fullname` is itself `trunc 63`-capped by the chart, so 63 is the whole
    // reachable range. The band that broke starts at 58; sweep from 50 for margin,
    // and include adversarial shapes: a 36-byte cut landing on a dash (so
    // `trimSuffix` fires), and names that already END in a mover suffix — the
    // inputs a plain append-and-cap scheme collides on.
    let mut fullnames: Vec<String> = (50..=63).map(|n| "r".repeat(n)).collect();
    fullnames.push(format!("{}-{}", "a".repeat(35), "b".repeat(27))); // cut lands on '-'
    fullnames.push(format!("{}-stream", "c".repeat(50))); // 57, ends "-stream"
    fullnames.push(format!("{}-stream-mover", "d".repeat(50))); // 63, ends "-stream-mover"
    fullnames.push(format!("{}-snapshot-replication-mover", "e".repeat(36))); // 63
    fullnames.push("kopiur".to_string()); // the default release
    fullnames.push("k".to_string()); // shortest plausible

    for fullname in &fullnames {
        let base = chart_mover_base(fullname);
        // The chart appends whole suffixes to the capped stem.
        let chart_mover = format!("{base}-mover");
        let chart_stream = format!("{base}-stream-mover");
        let chart_srepl = format!("{base}-snapshot-replication-mover");
        let chart_central = format!("{base}-central-mover");

        // (1) Both sides agree — the controller derives from the chart's mover name.
        assert_eq!(
            stream_mover_name(&chart_mover),
            chart_stream,
            "stream name diverged from the chart at fullname len {}",
            fullname.len()
        );
        assert_eq!(
            snapshot_replication_mover_name(&chart_mover),
            chart_srepl,
            "snapshot-replication name diverged from the chart at fullname len {}",
            fullname.len()
        );
        assert_eq!(
            central_mover_name(&chart_mover),
            chart_central,
            "central name diverged from the chart at fullname len {}",
            fullname.len()
        );

        // (2) Pairwise distinct: the stream role carries `pods/exec` and must never
        // share an object name — or a minted ServiceAccount — with either sibling.
        assert_ne!(
            chart_stream,
            chart_mover,
            "the pods/exec stream role collided with the generic mover role at \
             fullname len {}",
            fullname.len()
        );
        assert_ne!(
            chart_stream,
            chart_srepl,
            "the stream and snapshot-replication roles collided at fullname len {}",
            fullname.len()
        );
        assert_ne!(
            chart_srepl,
            chart_mover,
            "the snapshot-replication role collided with the generic mover role at \
             fullname len {}",
            fullname.len()
        );

        // The central role is bound in MANY namespaces to one ServiceAccount, so it
        // must never share a name with a role that carries more than it does.
        for other in [&chart_mover, &chart_stream, &chart_srepl] {
            assert_ne!(
                chart_central,
                *other,
                "the central mover role collided with {other} at fullname len {}",
                fullname.len()
            );
        }

        // (3) Every emitted name is applyable.
        for name in [&chart_mover, &chart_stream, &chart_srepl, &chart_central] {
            assert!(
                is_dns1123_subdomain_63(name),
                "not a valid <=63-byte DNS-1123 subdomain ({} bytes): {name}",
                name.len()
            );
        }
    }
}

/// The off-chart path: a hand-set `KOPIUR_MOVER_CLUSTERROLE` long enough that even
/// the stem overflows a suffix's budget. Chart agreement is irrelevant there (that
/// operator ships their own roles), but the three identities must still be pairwise
/// distinct and applyable — a collision here would hand a stream Job the generic
/// mover ServiceAccount just as surely as the chart-side one did.
#[test]
fn a_hand_set_mover_role_name_still_yields_three_distinct_identities() {
    let mut bases: Vec<String> = (36..=63)
        .map(|n| format!("{}-mover", "z".repeat(n)))
        .collect();
    // Adversarial: a base that ALREADY ends in one of the derived suffixes, which is
    // what a plain truncate-and-append scheme collides on.
    bases.push(format!("{}-stream-mover", "y".repeat(50)));
    bases.push(format!("{}-snapshot-replication-mover", "x".repeat(36)));
    bases.push("z".repeat(63)); // no `-mover` suffix at all
    bases.push("acme-backup".to_string()); // short custom name

    for base in &bases {
        let stream = stream_mover_name(base);
        let srepl = snapshot_replication_mover_name(base);
        let central = central_mover_name(base);
        assert_ne!(stream, *base, "stream collided with the mover role: {base}");
        assert_ne!(srepl, *base, "srepl collided with the mover role: {base}");
        assert_ne!(stream, srepl, "stream collided with srepl: {base}");
        assert_ne!(
            central, *base,
            "central collided with the mover role: {base}"
        );
        assert_ne!(central, stream, "central collided with stream: {base}");
        assert_ne!(central, srepl, "central collided with srepl: {base}");
        for name in [&stream, &srepl, &central] {
            assert!(
                is_dns1123_subdomain_63(name),
                "not a valid <=63-byte DNS-1123 subdomain ({} bytes): {name}",
                name.len()
            );
        }
        // Deterministic across calls (server-side apply idempotence).
        assert_eq!(stream, stream_mover_name(base));
        assert_eq!(srepl, snapshot_replication_mover_name(base));
    }
}

/// The scheme above is only real if the TEMPLATE implements it. Pin the three
/// properties the Rust derivation depends on: one shared stem helper, capped at
/// `MOVER_BASE_NAME_MAX`, and three names that append their suffix WHOLE with no
/// further truncation (a `trunc 63` back on any of them re-introduces the
/// collision this fixes).
#[test]
fn chart_helpers_cap_the_mover_stem_not_the_finished_name() {
    let tpl = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/helm/kopiur/templates/_helpers.tpl"
    ))
    .expect("the chart helpers template must be readable from the workspace");
    let body = |name: &str| -> String {
        tpl.split(&format!(r#"define "kopiur.{name}""#))
            .nth(1)
            .and_then(|rest| rest.split("{{- end }}").next())
            .unwrap_or_else(|| panic!("kopiur.{name} must exist in the chart"))
            .to_string()
    };

    let base = body("moverBaseName");
    assert!(
        base.contains(&format!("trunc {MOVER_BASE_NAME_MAX}")),
        "kopiur.moverBaseName must cap the stem at {MOVER_BASE_NAME_MAX} (63 minus the \
         longest mover suffix); got: {base}"
    );
    assert!(
        base.contains(r#"trimSuffix "-""#),
        "kopiur.moverBaseName must drop a trailing dash left by the cut; got: {base}"
    );

    for (helper, suffix) in [
        ("moverName", "-mover"),
        ("streamMoverName", "-stream-mover"),
        ("centralMoverName", "-central-mover"),
        (
            "snapshotReplicationMoverName",
            "-snapshot-replication-mover",
        ),
    ] {
        let h = body(helper);
        assert!(
            h.contains(&format!(
                r#"printf "%s{suffix}" (include "kopiur.moverBaseName" .)"#
            )),
            "kopiur.{helper} must append `{suffix}` to the shared, pre-capped stem; got: {h}"
        );
        assert!(
            !h.contains("trunc"),
            "kopiur.{helper} must NOT truncate the finished name — that cuts the suffix \
             away and collapses the pods/exec stream role onto the generic mover role; \
             got: {h}"
        );
    }
}

#[test]
fn missing_wi_sa_message_is_actionable_per_cloud() {
    use kopiur_api::creds::WorkloadIdentityCloud;
    for (cloud, annotation) in [
        (WorkloadIdentityCloud::S3, "eks.amazonaws.com/role-arn"),
        (
            WorkloadIdentityCloud::Azure,
            "azure.workload.identity/client-id",
        ),
        (WorkloadIdentityCloud::Gcs, "iam.gke.io/gcp-service-account"),
    ] {
        let msg =
            missing_workload_identity_sa_message("backup-mover", "trilium", cloud, "the mover Job");
        // What: the exact SA and namespace, and WHICH pod needs it there.
        assert!(msg.contains("`backup-mover`"), "{msg}");
        assert!(msg.contains("`trilium`"), "{msg}");
        assert!(msg.contains("where the mover Job runs"), "{msg}");
        // Why: kopiur never creates it.
        assert!(msg.contains("never creates"), "{msg}");
        // Fix: the cloud-specific federation annotation.
        assert!(msg.contains(annotation), "{msg}");

        // The server variant names the server, so the user fixes the RIGHT
        // namespace (#416: a ClusterRepository server may run far from any mover).
        let server_msg = missing_workload_identity_sa_message(
            "backup-mover",
            "trilium",
            cloud,
            WI_CONSUMER_SERVER,
        );
        assert!(
            server_msg.contains("where the kopia web-UI server (spec.server) runs"),
            "{server_msg}"
        );
    }
}

#[test]
fn mover_run_identity_decorates_the_azure_label_only_when_azure() {
    let azure = MoverRunIdentity {
        service_account: Some("backup-mover".into()),
        azure_workload_identity: true,
    };
    let mut labels = std::collections::BTreeMap::new();
    azure.decorate_labels(&mut labels);
    assert_eq!(
        labels
            .get(kopiur_api::consts::AZURE_WORKLOAD_IDENTITY_LABEL)
            .map(String::as_str),
        Some("true")
    );

    let plain = MoverRunIdentity {
        service_account: Some("kopiur-mover".into()),
        azure_workload_identity: false,
    };
    let mut labels = std::collections::BTreeMap::new();
    plain.decorate_labels(&mut labels);
    assert!(labels.is_empty());
}

// --- select_workload_identity: the one WI choice every launch site shares ---

fn wi_backend(json: serde_json::Value) -> kopiur_api::backend::Backend {
    serde_json::from_value(json).expect("backend")
}

#[test]
fn select_workload_identity_first_sa_and_azure_or() {
    use kopiur_api::creds::WorkloadIdentityCloud;
    let s3_wi = wi_backend(serde_json::json!({
        "s3": { "bucket": "b", "auth": { "workloadIdentity": { "serviceAccountName": "s3-sa" } } }
    }));
    let azure_wi = wi_backend(serde_json::json!({
        "azure": { "container": "c", "storageAccount": "acct",
                   "auth": { "workloadIdentity": { "serviceAccountName": "az-sa" } } }
    }));
    let s3_static = wi_backend(serde_json::json!({
        "s3": { "bucket": "b", "auth": { "secretRef": { "name": "keys" } } }
    }));

    // The first WI backend names the SA and the hint cloud; Azure is OR'd.
    assert_eq!(
        select_workload_identity(&[&s3_static, &s3_wi, &azure_wi]),
        Some(WiChoice {
            sa: "s3-sa".into(),
            first_cloud: WorkloadIdentityCloud::S3,
            azure: true,
        })
    );
    assert_eq!(
        select_workload_identity(&[&s3_wi]),
        Some(WiChoice {
            sa: "s3-sa".into(),
            first_cloud: WorkloadIdentityCloud::S3,
            azure: false,
        })
    );
    assert_eq!(
        select_workload_identity(&[&azure_wi]).map(|c| (c.first_cloud, c.azure)),
        Some((WorkloadIdentityCloud::Azure, true))
    );
    // No WI backend → no choice (the caller mints the operator's own SA).
    assert_eq!(select_workload_identity(&[&s3_static]), None);
    assert_eq!(select_workload_identity(&[]), None);
}
