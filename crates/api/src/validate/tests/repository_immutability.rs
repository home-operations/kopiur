use super::*;

// --- create-time immutability (ADR-0005 §7) -----------------------------

fn repo_spec_create(
    enc_secret: &str,
    splitter: Option<&str>,
    hash: Option<&str>,
    create_enc: Option<&str>,
) -> RepositorySpec {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::{CreateBehavior, Encryption, SecretKeyRef};
    RepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        }),
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: enc_secret.into(),
                namespace: None,
                key: None,
            },
        }),
        create: Some(CreateBehavior {
            enabled: true,
            encryption: create_enc.map(String::from),
            splitter: splitter.map(String::from),
            hash: hash.map(String::from),
            ecc: None,
        }),
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        identity_defaults: None,
        server: None,
        maintenance: None,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        suspend: false,
        health: None,
        parameters: None,
        deletion_protection: None,
        concurrency: None,
    }
}

#[test]
fn repository_immutability_accepts_unchanged_fields() {
    let old = repo_spec_create("pw", Some("FIXED-4M"), Some("BLAKE2B-256"), Some("AES256"));
    let new = old.clone();
    assert!(validate_repository_immutability(&old, &new).is_empty());
}

#[test]
fn repository_immutability_allows_changed_password_secret_ref() {
    // Renaming/repointing the password Secret is NOT an immutable change: kopia
    // fixes only the resolved password value, never the Secret reference, so a
    // rename with identical content must pass admission (regression: a GitOps
    // Secret rename used to wedge the whole Kustomization).
    let old = repo_spec_create("kopia-creds", None, None, None);
    let new = repo_spec_create("kopia-creds-renamed", None, None, None);
    assert!(
        validate_repository_immutability(&old, &new).is_empty(),
        "changing only the password Secret ref must be allowed"
    );
}

#[test]
fn cluster_repository_immutability_allows_changed_password_secret_ref() {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::{CreateBehavior, Encryption, SecretKeyRef};
    let mk = |secret: &str| ClusterRepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/r".into(),
            volume: None,
        }),
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: secret.into(),
                namespace: Some("kopia-system".into()),
                key: None,
            },
        }),
        create: Some(CreateBehavior {
            enabled: true,
            encryption: None,
            splitter: Some("FIXED-4M".into()),
            hash: None,
            ecc: None,
        }),
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        server: None,
        allowed_namespaces: AllowedNamespaces::All(true),
        identity_defaults: None,
        maintenance: None,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        suspend: false,
        health: None,
        parameters: None,
        deletion_protection: None,
        concurrency: None,
        credential_projection: None,
        execution: None,
    };
    assert!(
        validate_cluster_repository_immutability(&mk("creds"), &mk("creds-renamed")).is_empty(),
        "changing only the password Secret ref must be allowed"
    );
}

#[test]
fn repository_immutability_rejects_changed_ecc() {
    use crate::common::Ecc;
    let mut old = repo_spec_create("pw", None, None, None);
    let mut new = old.clone();
    if let Some(c) = old.create.as_mut() {
        c.ecc = Some(Ecc {
            algorithm: Some("REED-SOLOMON-CRC32".into()),
            overhead_percent: Some(2),
        });
    }
    if let Some(c) = new.create.as_mut() {
        c.ecc = Some(Ecc {
            algorithm: Some("REED-SOLOMON-CRC32".into()),
            overhead_percent: Some(5), // changed overhead → immutable
        });
    }
    let errs = validate_repository_immutability(&old, &new);
    assert!(errs.contains(&ValidationError::Immutable {
        field: "create.ecc".to_string()
    }));
    // Unchanged ECC → no error.
    assert!(validate_repository_immutability(&old, &old.clone()).is_empty());
}

#[test]
fn repository_immutability_rejects_changed_splitter_hash_and_create_encryption() {
    let old = repo_spec_create("pw", Some("FIXED-4M"), Some("BLAKE2B-256"), Some("AES256"));
    let new = repo_spec_create("pw", Some("DYNAMIC"), Some("HMAC-SHA256"), Some("CHACHA20"));
    let errs = validate_repository_immutability(&old, &new);
    assert!(errs.contains(&ValidationError::Immutable {
        field: "create.splitter".to_string()
    }));
    assert!(errs.contains(&ValidationError::Immutable {
        field: "create.hash".to_string()
    }));
    assert!(errs.contains(&ValidationError::Immutable {
        field: "create.encryption".to_string()
    }));
    // Unchanged encryption secret → no `encryption` immutable error.
    assert!(!errs.contains(&ValidationError::Immutable {
        field: "encryption".to_string()
    }));
}

#[test]
fn repository_immutability_tolerates_absent_create_on_both_sides() {
    // create absent ⇒ no algos pinned; unchanged ⇒ no immutable errors.
    let mut old = repo_spec_create("pw", None, None, None);
    old.create = None;
    let new = old.clone();
    assert!(validate_repository_immutability(&old, &new).is_empty());
}

#[test]
fn cluster_repository_immutability_rejects_changed_splitter() {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::{CreateBehavior, Encryption, SecretKeyRef};
    let mk = |splitter: &str| ClusterRepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/r".into(),
            volume: None,
        }),
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: Some("kopia-system".into()),
                key: None,
            },
        }),
        create: Some(CreateBehavior {
            enabled: true,
            encryption: None,
            splitter: Some(splitter.into()),
            hash: None,
            ecc: None,
        }),
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        server: None,
        allowed_namespaces: AllowedNamespaces::All(true),
        identity_defaults: None,
        maintenance: None,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        suspend: false,
        health: None,
        parameters: None,
        deletion_protection: None,
        concurrency: None,
        credential_projection: None,
        execution: None,
    };
    let old = mk("FIXED-4M");
    let same = mk("FIXED-4M");
    assert!(validate_cluster_repository_immutability(&old, &same).is_empty());
    let changed = mk("DYNAMIC");
    assert!(
        validate_cluster_repository_immutability(&old, &changed).contains(
            &ValidationError::Immutable {
                field: "create.splitter".to_string()
            }
        )
    );
}
