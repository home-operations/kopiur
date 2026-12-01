use super::*;

// --- spec.seed (#380) ---------------------------------------------------

#[tokio::test]
async fn repository_seeding_from_a_cluster_repository_is_tenancy_gated() {
    // A namespaced Repository seeding from a cluster-scoped repository is a
    // CONSUMER of it, so it goes through the same fail-closed
    // allowedNamespaces gate as any other consumer ref. No client to
    // resolve the gate => deny, naming the field.
    let spec = repo_spec_with_seed(json!({
        "from": { "repository": { "kind": "ClusterRepository", "name": "offsite" } }
    }));
    let resp = dispatch(&admission_request("Repository", spec), None).await;
    assert!(!resp.allowed, "{:?}", resp.result.message);
    assert!(
        resp.result
            .message
            .starts_with("spec.seed.from.repository: "),
        "{:?}",
        resp.result.message
    );
    assert!(resp.result.message.contains("denying"));
}

#[tokio::test]
async fn repository_seeding_from_a_namespaced_repository_is_not_tenancy_gated() {
    // Cross-namespace `Repository` references are a supported, RBAC-gated
    // shape — the tenancy gate only covers ClusterRepository.
    let spec = repo_spec_with_seed(json!({
        "from": { "repository": { "name": "offsite", "namespace": "dr" } }
    }));
    let resp = dispatch(&admission_request("Repository", spec), None).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
}

#[tokio::test]
async fn cluster_repository_seed_ref_skips_the_tenancy_gate() {
    // The gate answers "may THIS namespace use that ClusterRepository", and
    // a cluster-scoped author has no consumer namespace — running it here
    // would deny every cluster-to-cluster seed with NoConsumerNamespace.
    // Same seed source that the Repository handler denies above.
    let spec = json!({
        "backend": { "s3": { "bucket": "live", "endpoint": "s3.local" } },
        "encryption": { "passwordSecretRef": { "name": "creds", "namespace": "kopiur-system" } },
        "allowedNamespaces": { "all": true },
        "seed": { "from": { "repository": { "kind": "ClusterRepository", "name": "offsite" } } },
    });
    let resp = dispatch(&admission_request("ClusterRepository", spec), None).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
}

#[tokio::test]
async fn cluster_repository_cannot_seed_from_itself() {
    // `admission_request` names the object `repo`; a seed ref to `repo` is
    // this very object.
    let spec = json!({
        "backend": { "s3": { "bucket": "live", "endpoint": "s3.local" } },
        "encryption": { "passwordSecretRef": { "name": "creds", "namespace": "kopiur-system" } },
        "allowedNamespaces": { "all": true },
        "seed": { "from": { "repository": { "kind": "ClusterRepository", "name": "repo" } } },
    });
    let resp = dispatch(&admission_request("ClusterRepository", spec), None).await;
    assert!(!resp.allowed, "{:?}", resp.result.message);
    assert!(
        resp.result.message.contains("seeded from itself"),
        "{:?}",
        resp.result.message
    );
}

#[tokio::test]
async fn repository_cannot_seed_from_itself() {
    let spec = repo_spec_with_seed(json!({ "from": { "repository": { "name": "repo" } } }));
    let resp = dispatch(&admission_request("Repository", spec), None).await;
    assert!(!resp.allowed, "{:?}", resp.result.message);
    assert!(
        resp.result.message.contains("seeded from itself"),
        "{:?}",
        resp.result.message
    );
}

#[tokio::test]
async fn repository_seed_secret_must_be_co_resident_with_the_repository() {
    // The seeding Job runs in the Repository's namespace and loads the seed
    // backend's Secret via namespace-local `envFrom`.
    let spec = repo_spec_with_seed(json!({
        "from": { "backend": { "s3": {
            "bucket": "mirror",
            "endpoint": "offsite.example",
            "auth": { "secretRef": { "name": "mirror-creds", "namespace": "elsewhere" } },
        } } }
    }));
    let resp = dispatch(&admission_request("Repository", spec), None).await;
    assert!(!resp.allowed, "{:?}", resp.result.message);
    assert!(
        resp.result.message.contains("kopiur-system"),
        "{:?}",
        resp.result.message
    );

    // Omitted namespace = "this Repository's own" and is always legal.
    let ok = repo_spec_with_seed(json!({
        "from": { "backend": { "s3": {
            "bucket": "mirror",
            "endpoint": "offsite.example",
            "auth": { "secretRef": { "name": "mirror-creds" } },
        } } }
    }));
    let resp = dispatch(&admission_request("Repository", ok), None).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
}

#[tokio::test]
async fn a_repository_without_seed_is_unaffected() {
    // The whole block is opt-in: no seed, no new gate, no new denial.
    let spec = json!({
        "backend": { "s3": { "bucket": "live", "endpoint": "s3.local" } },
        "encryption": { "passwordSecretRef": { "name": "creds" } },
    });
    let resp = dispatch(&admission_request("Repository", spec), None).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
}
