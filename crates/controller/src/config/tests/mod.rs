use super::*;

// Formerly in scope via the flat `config.rs`.
use super::args::{parse_max_concurrent_jobs, parse_or_default};
use clap::Parser;
use kopiur_api::env::flag_bool;

use serial_test::serial;

// Every test that PARSES is `#[serial]`, not only the two that mutate the
// env: clap consults the process env for every `env = ...` field on every
// parse, so an unmarked parsing test could observe the env-mutating tests'
// vars mid-flight (`set_var` is process-global; Rust runs tests
// concurrently by default). This is the repo's established env-test idiom.

fn parse(args: &[&str]) -> ControllerArgs {
    ControllerArgs::try_parse_from(std::iter::once("kopiur-controller").chain(args.iter().copied()))
        .expect("args must parse")
}

fn resolve(args: &[&str]) -> ControllerConfig {
    parse(args).resolve().expect("config must resolve")
}

mod chart_contract;
mod env_fallback;
mod job_caps;
mod mover_image;
mod parsing;
mod runtime_tuning;
