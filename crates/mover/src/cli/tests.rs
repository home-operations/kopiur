use super::*;
use serial_test::serial;

// Every parsing test is `#[serial]`: clap consults the process env for
// every `env = ...` field on every parse, so a test that mutates the env
// could poison a concurrently-running parse (the repo's env-test idiom).

fn parse(args: &[&str]) -> MoverCli {
    MoverCli::try_parse_from(std::iter::once("kopiur-mover").chain(args.iter().copied()))
        .expect("args must parse")
}

// --- the deployed-cluster argv contract (jobs.rs / server/build.rs /
// browse session probe): each shape must keep parsing exactly as the
// hand-rolled dispatch did. ---

#[test]
#[serial]
fn no_args_is_run_once_with_env_spec_path() {
    let cli = parse(&[]);
    assert!(cli.command.is_none());
    assert_eq!(cli.work_spec, None);
}

#[test]
#[serial]
fn positional_path_is_run_once() {
    let cli = parse(&["/spec/work.json"]);
    assert!(cli.command.is_none());
    assert_eq!(cli.work_spec, Some(PathBuf::from("/spec/work.json")));
}

#[test]
#[serial]
fn ready_is_the_probe_mode() {
    assert!(matches!(
        parse(&["ready"]).command,
        Some(MoverCommand::Ready)
    ));
}

#[test]
#[serial]
fn serve_without_path_uses_env_spec_path() {
    match parse(&["serve"]).command {
        Some(MoverCommand::Serve { spec: None }) => {}
        other => panic!("expected bare serve, got {other:?}"),
    }
}

#[test]
#[serial]
fn serve_with_path() {
    match parse(&["serve", "/spec/server.json"]).command {
        Some(MoverCommand::Serve { spec: Some(p) }) => {
            assert_eq!(p, PathBuf::from("/spec/server.json"));
        }
        other => panic!("expected serve with path, got {other:?}"),
    }
}

#[test]
#[serial]
fn kopia_binary_flag_works_in_both_modes() {
    assert_eq!(
        parse(&["--kopia-binary", "/opt/kopia"]).kopia_binary(),
        Some("/opt/kopia")
    );
    // `global = true`: valid after the subcommand too.
    assert_eq!(
        parse(&["serve", "--kopia-binary", "/opt/kopia"]).kopia_binary(),
        Some("/opt/kopia")
    );
}

#[test]
#[serial]
fn empty_overrides_mean_unset() {
    let cli = parse(&["--kopia-binary=", "--result-configmap="]);
    assert_eq!(cli.kopia_binary(), None);
    assert_eq!(cli.result_configmap(), None);
}

#[test]
#[serial]
fn result_configmap_env_does_not_conflict_with_subcommands() {
    // A set KOPIUR_RESULT_CONFIGMAP must never break a `serve`/`ready`
    // invocation (the flags are global precisely so env-provided values
    // can't collide with subcommand parsing).
    // SAFETY: serialized by #[serial] against every other test in this module.
    unsafe { std::env::set_var(RESULT_CONFIGMAP, "bootstrap-result") };
    let cli = MoverCli::try_parse_from(["kopiur-mover", "serve"]);
    unsafe { std::env::remove_var(RESULT_CONFIGMAP) };
    let cli = cli.expect("serve must parse with the env set");
    assert_eq!(cli.result_configmap(), Some("bootstrap-result"));
}

#[test]
#[serial]
fn kopia_binary_env_fallback_and_flag_precedence() {
    // SAFETY: serialized by #[serial] against every other test in this module.
    unsafe { std::env::set_var(KOPIA_BINARY, "/env/kopia") };
    let from_env = parse(&[]);
    let from_flag = parse(&["--kopia-binary", "/flag/kopia"]);
    unsafe { std::env::remove_var(KOPIA_BINARY) };
    assert_eq!(from_env.kopia_binary(), Some("/env/kopia"));
    assert_eq!(from_flag.kopia_binary(), Some("/flag/kopia"));
}

// clap derive self-check: catches attribute mistakes (conflicting ids,
// bad defaults, positional/subcommand clashes) that only surface at
// runtime otherwise.
#[test]
fn clap_debug_assert() {
    use clap::CommandFactory as _;
    MoverCli::command().debug_assert();
}
