#[test]
fn dest_kopia_password_env_is_stable() {
    // The controller stamps this exact name onto the mover Job's env
    // (via secretKeyRef) and the replication mover reads it back — a
    // silent rename would strand the destination password. Must also stay
    // under the KOPIUR_DEST_ prefix so the projected-Secret reap and the
    // env-collision rule (issue #200) both cover it.
    assert_eq!(super::DEST_KOPIA_PASSWORD, "KOPIUR_DEST_KOPIA_PASSWORD");
    assert!(
        super::DEST_KOPIA_PASSWORD.starts_with(kopiur_api::creds::DEST_ENV_PREFIX),
        "the destination password must ride the KOPIUR_DEST_ prefix"
    );
}

#[test]
fn seed_kopia_password_env_is_stable() {
    // Same contract as the destination password above (issue #380): the
    // controller stamps this exact name onto the seeding bootstrap Job and
    // the mover reads it back, so a silent rename would strand the seed
    // source's password. Riding the KOPIUR_SEED_ prefix is what keeps the
    // projected-Secret reap and the env-collision rule covering it.
    assert_eq!(super::SEED_KOPIA_PASSWORD, "KOPIUR_SEED_KOPIA_PASSWORD");
    assert!(
        super::SEED_KOPIA_PASSWORD.starts_with(kopiur_api::creds::SEED_ENV_PREFIX),
        "the seed source password must ride the KOPIUR_SEED_ prefix"
    );
    // A repository can be both a seed target and a replication source, so
    // the two password envs must not alias.
    assert_ne!(super::SEED_KOPIA_PASSWORD, super::DEST_KOPIA_PASSWORD);
}
