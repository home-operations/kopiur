use super::*;

#[test]
fn kopia_bin_resolution_order_is_flag_env_path() {
    let flag = Path::new("/opt/kopia");
    assert_eq!(
        resolve_kopia_bin(Some(flag), Some("/env/kopia")),
        PathBuf::from("/opt/kopia"),
        "--kopia-bin wins"
    );
    assert_eq!(
        resolve_kopia_bin(None, Some("/env/kopia")),
        PathBuf::from("/env/kopia"),
        "KOPIUR_KOPIA_BINARY next"
    );
    assert_eq!(
        resolve_kopia_bin(None, None),
        PathBuf::from("kopia"),
        "PATH lookup last"
    );
    assert_eq!(
        resolve_kopia_bin(None, Some("")),
        PathBuf::from("kopia"),
        "an empty env override is ignored"
    );
}

#[test]
fn bin_availability_checks_explicit_paths_and_path_search() {
    // An explicit path that doesn't exist is unavailable.
    assert!(!kopia_bin_available(
        Path::new("/definitely/not/here/kopia"),
        Some("/usr/bin")
    ));
    // A bare name is searched on the supplied PATH only.
    let dir = std::env::temp_dir().join(format!("kopiur-bin-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("fake-kopia"), "#!/bin/sh\n").unwrap();
    assert!(kopia_bin_available(
        Path::new("fake-kopia"),
        Some(dir.to_str().unwrap())
    ));
    assert!(!kopia_bin_available(
        Path::new("fake-kopia"),
        Some("/empty")
    ));
    assert!(!kopia_bin_available(Path::new("fake-kopia"), None));
    let _ = std::fs::remove_dir_all(&dir);
}

/// #725: `--local` read only a key literally named `KOPIA_PASSWORD`.
#[test]
fn custom_password_key_becomes_kopia_password() {
    let secret = BTreeMap::from([("KOPIUR_PASSWORD".to_string(), "right".to_string())]);
    // A stray KOPIA_PASSWORD from another Secret must not win.
    let mut env = BTreeMap::from([
        ("KOPIUR_PASSWORD".to_string(), "right".to_string()),
        ("KOPIA_PASSWORD".to_string(), "stale".to_string()),
    ]);
    apply_password_key(&mut env, &secret, Some("KOPIUR_PASSWORD"));
    assert_eq!(env.get("KOPIA_PASSWORD").map(String::as_str), Some("right"));

    // Default key: untouched.
    let mut env = BTreeMap::from([("KOPIA_PASSWORD".to_string(), "pw".to_string())]);
    apply_password_key(&mut env, &secret, None);
    assert_eq!(env.get("KOPIA_PASSWORD").map(String::as_str), Some("pw"));
}

#[test]
fn secret_env_decodes_utf8_and_skips_binary_values() {
    let secret: Secret = serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": { "name": "creds" },
        "data": {
            // "password" base64.
            "KOPIA_PASSWORD": "cGFzc3dvcmQ=",
            // Raw 0xFF 0xFE — not UTF-8; skipped like envFrom would.
            "BINARY_BLOB": "//4="
        }
    }))
    .unwrap();
    let env = secret_env(&secret);
    assert_eq!(
        env.get("KOPIA_PASSWORD").map(String::as_str),
        Some("password")
    );
    assert!(!env.contains_key("BINARY_BLOB"));
}
