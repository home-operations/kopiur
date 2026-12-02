use super::*;

fn enc(key: Option<&str>) -> Encryption {
    serde_json::from_value(serde_json::json!({
        "passwordSecretRef": { "name": "creds", "key": key }
    }))
    .unwrap()
}

#[test]
fn password_key_defaults_to_kopia_password() {
    assert_eq!(password_secret_key(&enc(None)), "KOPIA_PASSWORD");
    assert_eq!(password_secret_key(&enc(Some("pw"))), "pw");
}

/// #725: only a key that is not literally `KOPIA_PASSWORD` needs a remap.
#[test]
fn only_a_custom_password_key_is_remapped() {
    assert_eq!(remapped_password_key(&enc(None)), None);
    assert_eq!(remapped_password_key(&enc(Some("KOPIA_PASSWORD"))), None);
    assert_eq!(
        remapped_password_key(&enc(Some("KOPIUR_PASSWORD"))),
        Some("KOPIUR_PASSWORD")
    );
}

#[test]
fn dest_env_prefix_is_stable() {
    assert_eq!(DEST_ENV_PREFIX, "KOPIUR_DEST_");
}

/// The controller writes this env var into replication mover Jobs and the
/// mover reads it back by name — a rename would silently break every
/// in-flight Job across a skewed upgrade, so the literal is pinned exactly
/// like [`DEST_ENV_PREFIX`]'s.
#[test]
fn dest_kopia_password_env_is_stable() {
    assert_eq!(DEST_KOPIA_PASSWORD_ENV, "KOPIUR_DEST_KOPIA_PASSWORD");
}

/// Same wire-contract pin as the destination pair: the controller writes
/// these into seeding bootstrap Jobs and the mover reads them back by name,
/// so a rename would silently break every in-flight Job across a skewed
/// upgrade.
#[test]
fn seed_env_names_are_stable() {
    assert_eq!(SEED_ENV_PREFIX, "KOPIUR_SEED_");
    assert_eq!(SEED_KOPIA_PASSWORD_ENV, "KOPIUR_SEED_KOPIA_PASSWORD");
}

/// The seed and destination overlays must never collide: one repository can
/// be both a seed target and a replication source, and a shared prefix
/// would make the two `envFrom` remaps ambiguous.
#[test]
fn seed_and_dest_prefixes_are_disjoint() {
    assert_ne!(SEED_ENV_PREFIX, DEST_ENV_PREFIX);
    assert!(!SEED_ENV_PREFIX.starts_with(DEST_ENV_PREFIX));
    assert!(!DEST_ENV_PREFIX.starts_with(SEED_ENV_PREFIX));
}
