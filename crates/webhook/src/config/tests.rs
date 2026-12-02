use super::*;
use serial_test::serial;

// Every parsing test is `#[serial]`: clap consults the process env for
// every `env = ...` field on every parse, so a test that mutates the env
// could poison a concurrently-running parse (the repo's env-test idiom).

fn parse(args: &[&str]) -> WebhookArgs {
    WebhookArgs::try_parse_from(std::iter::once("kopiur-webhook").chain(args.iter().copied()))
        .expect("args must parse")
}

#[test]
#[serial]
fn defaults_serve_plain_http_on_the_chart_port() {
    let args = parse(&[]);
    assert_eq!(args.addr, DEFAULT_ADDR.parse().unwrap());
    assert_eq!(args.tls_cert, None);
    assert_eq!(args.tls_key, None);
}

#[test]
#[serial]
fn flags_round_trip() {
    let args = parse(&[
        "--addr",
        "[::]:9443",
        "--tls-cert",
        "/tls/tls.crt",
        "--tls-key",
        "/tls/tls.key",
    ]);
    assert_eq!(args.addr, "[::]:9443".parse().unwrap());
    assert_eq!(args.tls_cert.as_deref(), Some("/tls/tls.crt"));
    assert_eq!(args.tls_key.as_deref(), Some("/tls/tls.key"));
}

#[test]
#[serial]
fn addr_invalid_value_fails_loudly_with_an_actionable_message() {
    let err = WebhookArgs::try_parse_from(["kopiur-webhook", "--addr", "not-an-addr"])
        .expect_err("garbage KOPIUR_WEBHOOK_ADDR must not silently fall back");
    let msg = err.to_string();
    assert!(msg.contains("KOPIUR_WEBHOOK_ADDR='not-an-addr'"), "{msg}");
    assert!(msg.contains("is not a valid address"), "{msg}");
    assert!(msg.contains("0.0.0.0:8443"), "{msg}");
    assert!(msg.contains("[::]:8443"), "{msg}");
    assert!(msg.contains("unset it for the default"), "{msg}");
}

#[test]
#[serial]
fn env_value_is_used_when_flag_is_absent() {
    // SAFETY: serialized by #[serial] against every other test in this module.
    unsafe { std::env::set_var(WEBHOOK_ADDR_ENV, "[::]:8443") };
    let args = parse(&[]);
    unsafe { std::env::remove_var(WEBHOOK_ADDR_ENV) };
    assert_eq!(args.addr, "[::]:8443".parse().unwrap());
}

#[test]
#[serial]
fn flag_beats_env() {
    // SAFETY: serialized by #[serial] against every other test in this module.
    unsafe { std::env::set_var(WEBHOOK_ADDR_ENV, "[::]:8443") };
    let args = parse(&["--addr", "127.0.0.1:9999"]);
    unsafe { std::env::remove_var(WEBHOOK_ADDR_ENV) };
    assert_eq!(args.addr, "127.0.0.1:9999".parse().unwrap());
}

// clap derive self-check: catches attribute mistakes (conflicting ids,
// bad defaults) that only surface at runtime otherwise.
#[test]
fn clap_debug_assert() {
    use clap::CommandFactory as _;
    WebhookArgs::command().debug_assert();
}
