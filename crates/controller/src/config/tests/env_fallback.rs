use super::*;

// --- env fallback: one smoke test per plumbing direction. Exhaustive
// per-field env tests would re-test clap itself; the field↔env wiring is a
// single `env = CONST` attribute per field, and the consts are asserted by
// name here. `#[serial]` + unsafe set_var is the repo's env-test idiom
// (process-global state; Rust runs tests concurrently by default). ---

#[test]
#[serial_test::serial]
fn env_value_is_used_when_flag_is_absent() {
    // SAFETY: serialized by #[serial] against every other env-touching test.
    unsafe { std::env::set_var(HTTP_ADDR_ENV, "[::]:8081") };
    let cfg = resolve(&[]);
    unsafe { std::env::remove_var(HTTP_ADDR_ENV) };
    assert_eq!(cfg.http_addr, "[::]:8081".parse().unwrap());
}

#[test]
#[serial_test::serial]
fn flag_beats_env() {
    // SAFETY: serialized by #[serial] against every other env-touching test.
    unsafe { std::env::set_var(HTTP_ADDR_ENV, "[::]:8081") };
    let cfg = resolve(&["--http-addr", "127.0.0.1:9999"]);
    unsafe { std::env::remove_var(HTTP_ADDR_ENV) };
    assert_eq!(cfg.http_addr, "127.0.0.1:9999".parse().unwrap());
}

// clap derive self-check: catches attribute mistakes (conflicting ids,
// bad defaults) that only surface at runtime otherwise.
#[test]
#[serial]
fn clap_debug_assert() {
    use clap::CommandFactory as _;
    ControllerArgs::command().debug_assert();
}
